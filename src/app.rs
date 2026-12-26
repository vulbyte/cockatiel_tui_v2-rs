use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Global queue of supervisor messages (start/stop/build/crash events) that the
/// main loop drains into the log window. Kept out of the terminal so starting
/// modules never scribbles clear text over the ratatui screen.
pub static SUPERVISOR_LOGS: OnceLock<Arc<Mutex<VecDeque<crate::windows::log::LogEntry>>>> =
    OnceLock::new();

/// A wake signal the main loop selects on, so freshly produced log lines redraw
/// immediately instead of waiting for the next periodic deadline. Producers
/// (supervisor messages, module stdout readers) call [`log_wake`]`.notify_one()`
/// after enqueueing; the loop drains the queues on wakeup.
static LOG_WAKE: OnceLock<tokio::sync::Notify> = OnceLock::new();

/// The global log-line wake signal (see [`LOG_WAKE`]).
pub fn log_wake() -> &'static tokio::sync::Notify {
    LOG_WAKE.get_or_init(tokio::sync::Notify::new)
}

/// Push a supervisor message into the global log queue (shown in the log
/// window, not the terminal).
pub fn supervisor_log_global(message: String) {
    let q = SUPERVISOR_LOGS.get_or_init(|| Arc::new(Mutex::new(VecDeque::new())));
    let mut q = q.lock().unwrap();
    q.push_back(crate::windows::log::LogEntry {
        timestamp: String::new(),
        source: "supervisor".to_string(),
        message,
        event_type: 1,
    });
    while q.len() > 500 {
        q.pop_front();
    }
    log_wake().notify_one();
}

// The log DATA lives in the process-wide `LogCore` (`crate::cores::log`), which
// owns the lines and the drawing. These are just the producer / snapshot entry
// points (the main loop and the pop-out sync); every log pane hooks into the
// same core, so they all show the same lines.
pub use crate::cores::log::log_core;

/// Append a line to the shared log core.
pub fn push_log_global(entry: crate::windows::log::LogEntry) {
    log_core().push(entry);
}

/// A snapshot of the shared log core, oldest first.
pub fn log_snapshot() -> Vec<crate::windows::log::LogEntry> {
    log_core().snapshot()
}

/// Replace the shared log core's lines (a detached window adopting the parent's
/// snapshot).
pub fn set_log_global(entries: Vec<crate::windows::log::LogEntry>) {
    log_core().set(entries);
}

/// The parent TUI's shared render snapshot, mirrored to detached pop-out
/// windows so every window of a view type shows the same data. The main loop
/// keeps it current; the WS server sends it to a child on connect and forwards
/// it on change. `module_status` is the FINAL displayed status per module (the
/// draw-loop supervisor overlays already applied), so a child can render the
/// engine's module list with the same statuses.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct SharedSnapshot {
    pub logs: Vec<crate::windows::log::LogEntry>,
    pub module_status: Vec<(String, String)>,
    pub connected: bool,
    pub engine_status: String,
}

/// The process-wide shared snapshot (one per process: the parent writes it, the
/// WS server reads it to seed a child).
pub static SHARED_SNAPSHOT: OnceLock<Arc<Mutex<SharedSnapshot>>> = OnceLock::new();

/// The shared snapshot cell, initialised on first use.
pub fn shared_snapshot() -> Arc<Mutex<SharedSnapshot>> {
    SHARED_SNAPSHOT
        .get_or_init(|| Arc::new(Mutex::new(SharedSnapshot::default())))
        .clone()
}

/// Copy the draw loop's sampled RSS map onto the stats the windows render:
/// each module row's `ram_bytes` and the engine row's `engine_ram_bytes`.
/// Missing keys become `None` (external/untracked modules show `—`).
pub fn apply_module_ram(state: &mut AppState) {
    let ram = state
        .module_ram
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for entry in &mut state.stats.module_entries {
        // A module's own report (which also covers remote modules) wins. Only
        // fill the gap from the local process sample, which exists solely for
        // modules this TUI launched; anything else stays `—`.
        if entry.ram_bytes.is_none() {
            entry.ram_bytes = ram.get(&entry.name).copied();
        }
    }
    state.stats.engine_ram_bytes = ram.get("engine").copied();
}

/// Overlay a snapshot's per-module statuses onto `entries` (by name). Used by a
/// detached window to reproduce the parent's supervisor-status overlay.
pub fn apply_module_status(
    entries: &mut [crate::db::ModuleStatus],
    status: &[(String, String)],
) {
    for (name, st) in status {
        if let Some(e) = entries.iter_mut().find(|e| &e.name == name) {
            e.status = st.clone();
        }
    }
}

/// Test-only: empty the shared main log buffer so a test starts from a known
/// state. The buffer is process-global and shared by parallel tests.
#[cfg(test)]
pub fn clear_log_global() {
    log_core().set(Vec::new());
}

use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use cockatiel_client::proto::Prompt;

use crate::colors::ColorConfig;
use crate::hotkeys::{Action, HotkeyConfig};
use crate::layout::LayoutState;
use crate::db::GlobalStats;
use crate::windows::log::LogEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowId {
    Logo,
    Log,
    Modules,
    Chart,
    /// Metrics viewer: the `stats_metrics` catalog plus a charted
    /// `stats_chart` series for the selected metric. Additive to the chart
    /// window's metrics mode (separate pane, own refresh/sort state).
    Metrics,
    Prompts,
    /// Detached pop-out user database view. NOT part of the embedded window
    /// cycle (`all()`), so it never joins the focus rotation.
    Users,
    /// Stream manager: schedule/update a stream's title, start time and
    /// thumbnail. Writes `stream_control`; the adapters poll `stream_schedule`.
    StreamManager,
    /// Detached user-management view: fuzzy search + per-user action menu
    /// (demerit / merit / score adjust / link account). Like `Users`,
    /// NOT part of the embedded window cycle.
    UserManagement,
    /// Audit view: held-for-review messages, approved or rejected in place. The
    /// data is TUI-only (the engine gates `audit_list`/`audit_approve`/
    /// `audit_reject` to the control surface).
    Audit,
    /// Timeline viewer: lists timeline events and lets the operator clean up
    /// deletable (logs + errors) events older than a chosen date, with the
    /// immutable delete_audit trail surfaced alongside.
    Timeline,
}

impl WindowId {
    pub fn name(&self) -> &'static str {
        match self {
            WindowId::Logo => "logo",
            WindowId::Log => "log",
            WindowId::Modules => "modules",
            WindowId::Chart => "chart",
            WindowId::Metrics => "metrics",
            WindowId::Prompts => "prompts",
            WindowId::Users => "users",
            WindowId::StreamManager => "stream_manager",
            WindowId::UserManagement => "user_management",
            WindowId::Audit => "audit",
            WindowId::Timeline => "timeline",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            WindowId::Logo => "cockatiel",
            WindowId::Log => "log",
            WindowId::Modules => "modules",
            WindowId::Chart => "message chart",
            WindowId::Metrics => "metrics",
            WindowId::Prompts => "prompts",
            WindowId::Users => "user database",
            WindowId::StreamManager => "stream manager",
            WindowId::UserManagement => "user management",
            WindowId::Audit => "audit",
            WindowId::Timeline => "timeline",
        }
    }
}

/// A mouse control drawn in a pane's 1-row header strip.
///
/// These reuse the existing pane actions — there are no header-only action
/// variants, so the keyboard and the mouse share one dispatch path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneHeaderButton {
    PopOut,
    SplitHorizontal,
    SplitVertical,
    Close,
}

impl PaneHeaderButton {
    /// Left-to-right order of the controls (narrow panes reveal them from the
    /// right, so `Close` is always the first one visible).
    pub const ALL: [PaneHeaderButton; 4] = [
        PaneHeaderButton::PopOut,
        PaneHeaderButton::SplitHorizontal,
        PaneHeaderButton::SplitVertical,
        PaneHeaderButton::Close,
    ];

    /// The exact 3-cell label drawn for this control.
    pub fn label(self) -> &'static str {
        match self {
            PaneHeaderButton::PopOut => "[T]",
            PaneHeaderButton::SplitHorizontal => "[h]",
            PaneHeaderButton::SplitVertical => "[v]",
            PaneHeaderButton::Close => "[x]",
        }
    }

    /// The existing pane action this control triggers, resolved against the
    /// pane's current view.
    pub fn action(self, view: crate::bsp::ViewType) -> Action {
        match self {
            PaneHeaderButton::PopOut => {
                Action::PopOut(view.window_id().name().to_string())
            }
            PaneHeaderButton::SplitHorizontal => Action::SplitHorizontal,
            PaneHeaderButton::SplitVertical => Action::SplitVertical,
            PaneHeaderButton::Close => Action::JoinPanes,
        }
    }
}

/// Lay out the pane-header controls right-aligned inside `area`.
///
/// Each label is exactly 3 cells (`[T] [h] [v] [x]`) with one space between
/// neighbours. Narrow panes reveal controls from the right, leaving at least
/// ~6 cells for the ` [v] view_name ` label:
///
/// | header width | controls                  |
/// |--------------|---------------------------|
/// | `< 9`        | none                      |
/// | `9..=12`     | `[x]`                     |
/// | `13..=16`    | `[v] [x]`                 |
/// | `17..=20`    | `[h] [v] [x]`             |
/// | `>= 21`      | `[T] [h] [v] [x]`         |
///
/// `allow_close == false` drops `[x]` (a single-pane tree has nothing to
/// join). Separators are gaps, not clickable cells.
pub fn pane_header_controls(area: Rect, allow_close: bool) -> Vec<(PaneHeaderButton, Rect)> {
    if area.width == 0 {
        return Vec::new();
    }
    let count: usize = match area.width {
        0..=8 => 0,
        9..=12 => 1,
        13..=16 => 2,
        17..=20 => 3,
        _ => 4,
    };
    // Drop `[x]` outright, then reveal the remaining controls from the right.
    // At one-control width a single-leaf tree therefore shows `[v]`, not an
    // empty strip.
    let available: Vec<PaneHeaderButton> = PaneHeaderButton::ALL
        .iter()
        .copied()
        .filter(|button| allow_close || *button != PaneHeaderButton::Close)
        .collect();
    let count = count.min(available.len());
    let controls = &available[available.len() - count..];
    let total = (count as u16) * 3 + count.saturating_sub(1) as u16;
    let mut x = area
        .x
        .saturating_add(area.width)
        .saturating_sub(total);
    let mut out = Vec::with_capacity(count);
    for (i, button) in controls.iter().enumerate() {
        if i > 0 {
            x = x.saturating_add(1);
        }
        out.push((
            *button,
            Rect { x, y: area.y, width: 3, height: 1 },
        ));
        x = x.saturating_add(3);
    }
    out
}

/// The control under `(x, y)` in a pane header, using the same layout as
/// [`pane_header_controls`]. Separator gaps and the label area return `None`.
pub fn pane_header_button_at(
    area: Rect,
    x: u16,
    y: u16,
    allow_close: bool,
) -> Option<PaneHeaderButton> {
    pane_header_controls(area, allow_close)
        .into_iter()
        .find(|(_, rect)| {
            x >= rect.x
                && x < rect.x.saturating_add(rect.width)
                && y >= rect.y
                && y < rect.y.saturating_add(rect.height)
        })
        .map(|(button, _)| button)
}

/// The control strip inside a pane header: one cell of right padding so the
/// controls never sit flush against the next pane's border.
fn pane_header_controls_area(area: Rect) -> Rect {
    Rect {
        width: area.width.saturating_sub(1),
        ..area
    }
}

/// Clip header label spans to `max_width` display cells, appending an ellipsis
/// when they do not fit. The ellipsis uses the last span's background so it
/// stays part of the strip.
fn clip_header_spans(
    spans: Vec<ratatui::text::Span<'static>>,
    max_width: u16,
    bg: ratatui::style::Color,
) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::style::{Color, Style};
    use ratatui::text::Span;
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    let max = max_width as usize;
    if max == 0 {
        return Vec::new();
    }
    let total: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if total <= max {
        return spans;
    }
    let budget = max.saturating_sub(1);
    let mut used = 0usize;
    let mut out: Vec<Span<'static>> = Vec::new();
    for span in spans {
        if used >= budget {
            break;
        }
        let style = span.style;
        let mut piece = String::new();
        for ch in span.content.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + w > budget {
                break;
            }
            piece.push(ch);
            used += w;
        }
        if !piece.is_empty() {
            out.push(Span::styled(piece, style));
        }
    }
    out.push(Span::styled("…", Style::default().fg(Color::Black).bg(bg)));
    out
}

/// An unanswered prompt from the engine (or another module), shown as a dialog.
pub struct PendingPrompt {
    pub prompt: Prompt,
    pub deadline: Instant,
    /// Typed text for free-text prompts (`prompt.input_label` is non-empty).
    pub text_input: String,
    /// One value per `prompt.fields` entry, prefilled from each field's
    /// `initial` (booleans default to "false"). Empty for non-form prompts.
    pub form_values: Vec<String>,
    /// Which form field currently has focus. Ignored when not a form.
    pub form_focus: usize,
}

/// A credential-entry session answered through the prompt subwindow: one
/// PendingPrompt per credential field. When every field has been answered, the
/// collected values are sent to the engine as a `set_credentials` query.
pub struct CredentialSession {
    /// Module being configured.
    pub module_name: String,
    /// (credential field key, prompt_id_uuid7) for each open prompt.
    pub fields: Vec<(String, String)>,
    /// Values collected so far, keyed by field key.
    pub collected: HashMap<String, String>,
}

/// One "Share settings?" question queued while adding remote modules. The
/// TUI-local prompt asks whether the remote alias should share settings with
/// an existing local base module.
#[derive(Debug, Clone)]
pub struct PendingShareChoice {
    /// Selected remote source module name (e.g. `fish`).
    pub source: String,
    /// Existing local base module name to share with.
    pub base: String,
    /// TUI-local prompt id awaiting the yes/no answer.
    pub prompt_id: String,
}

/// A `node_add_modules` request held in the TUI until every matching
/// "Share settings?" prompt has been answered. On yes the source->base pair is
/// added to `share_settings`; on no it is omitted.
#[derive(Debug, Clone)]
pub struct PendingNodeAddModules {
    pub node_id: String,
    pub system_name: String,
    pub modules: Vec<String>,
    pub start: bool,
    pub share_settings: HashMap<String, String>,
    pub choices: Vec<PendingShareChoice>,
}

/// Which config a config-editor session is pointed at.
///
/// The engine owns a `.env` + `config.json` exactly like a module does, but it
/// is not a plugin — no manifest, no discovered directory, nothing the module
/// list can name. So it is a target in its own right rather than a special
/// name: the SAME editor is opened against a different directory, and the
/// post-save restart warning differs (the engine has boot-bound settings, a
/// module only needs relaunching).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigTarget {
    Engine,
    Module,
    /// The user database's own config.json (its rank decay, score divisor,
    /// etc.). The user-db is self-contained and reads only this file.
    UserDb,
    /// The TUI's own config.json (`launch_engine`, `auto_start`,
    /// `terminal_emulator`, ...). Settings here take effect on the next TUI
    /// launch.
    Tui,
}

pub trait Window {
    fn render(&mut self, area: Rect, buf: &mut Buffer, is_active: bool, stats: &GlobalStats, colors: &ColorConfig, hotkeys: &HotkeyConfig, prompts: &[PendingPrompt]);
    fn handle_key(&mut self, _key: KeyEvent, _stats: &mut GlobalStats) -> Option<Action> { None }
    fn handle_mouse(&mut self, _mouse: MouseEvent, _area: Rect) -> Option<Action> { None }
    /// The module currently selected in this window (used to fill in the name
    /// for module actions resolved from the hotkey config).
    fn selected_module_name(&self, _stats: &GlobalStats) -> Option<String> { None }
    /// The uuid7 of the held-for-audit message currently selected in this
    /// window, if any. The mirror of [`Window::selected_module_name`] for the
    /// audit view: the audit actions (`audit_approve` / `audit_reject`) are
    /// bound in the key map with an empty payload, and this is what
    /// `fill_window_action` resolves the target from. Default `None` because a
    /// window with no audit list has no message to act on.
    fn selected_audit_uuid(&self, _stats: &GlobalStats) -> Option<String> { None }
    /// Whether the focused window's selection IS a module, i.e. whether the
    /// per-module actions (start/stop/delete/...) have anything to act on.
    ///
    /// `None` from [`Window::selected_module_name`] is not enough to decide
    /// this: the app falls back to the first known module when no window
    /// claims a selection, so a window whose selected row is deliberately not
    /// a module has to say so explicitly or "stop" ends up killing a module
    /// the operator is not even looking at.
    fn selection_is_module(&self, _stats: &GlobalStats) -> bool { true }
    /// Whether the focused window's selection IS the engine row — the mirror of
    /// [`Window::selection_is_module`] for the two actions that exist only to
    /// act on the engine. Default `false` because "this window has no notion of
    /// the engine row" must not read as "the engine row is selected" any more
    /// than it reads as "a module is selected".
    fn selection_is_engine(&self, _stats: &GlobalStats) -> bool { false }
    /// Re-anchor the selection onto a module by name, so the cursor follows a
    /// module that was moved to another group (Shift+up/down stage moves).
    /// Default no-op; only the modules window tracks a module selection it can
    /// move.
    fn select_module_name(&mut self, _name: &str, _stats: &GlobalStats) {}
    /// A clickable link rendered by this window (e.g. a prompt's link), if any.
    fn pending_link(&self) -> Option<(Rect, String)> { None }
    /// Every clickable row of the rendered link. Windows that wrap a URL across
    /// several rows override this so each row is a click target; the default
    /// keeps the single-rectangle behaviour.
    fn pending_links(&self) -> Vec<(Rect, String)> {
        self.pending_link().into_iter().collect()
    }
    /// Append a log entry to this window (the log window displays them).
    ///
    /// The main loop now writes straight to the shared global buffer
    /// (`push_log_global`), so the trait hook is exercised only by tests; it
    /// stays as the window-facing entry point.
    #[allow(dead_code)]
    fn push_log(&mut self, _entry: LogEntry) {}
    /// Which prompt in the queue this window should highlight (only the
    /// prompts window uses this).
    fn set_prompt_selected(&mut self, _idx: usize) {}
    /// Enter the window's inline config editor for `target` (loads `.env` +
    /// `config.json` into editable rows, labelled `label`).
    fn start_config_editor(&mut self, _target: ConfigTarget, _label: &str, _dir: std::path::PathBuf) {}
    /// Open a module's config editor: reads prefer the module data dir with a
    /// read-only install fallback, saves always go to the data dir.
    fn start_module_config_editor(&mut self, _label: &str, _install_dir: &std::path::Path) {}
    /// The config the editor key should open, when THIS window can answer for
    /// its own selection. `None` means "the caller decides" — which is what a
    /// module row wants, because plugin directories live with the supervisor
    /// and not in the window. The engine row answers here, because no plugin
    /// list contains the engine.
    fn config_editor_target(&self, _stats: &GlobalStats) -> Option<(ConfigTarget, String, std::path::PathBuf)> { None }
    /// True when the window's config editor is active (it consumes all keys).
    fn in_editor(&self) -> bool { false }
    /// Directory the open config editor writes to (None when not editing).
    #[allow(dead_code)]
    fn editing_dir(&self) -> Option<&std::path::Path> { None }
    /// Handle a key while the config editor is active. Returns true when the
    /// key was consumed by the editor.
    fn editor_key(&mut self, _key: KeyEvent, _hotkeys: &HotkeyConfig) -> bool { false }
    /// Paste text into the active config editor (at the cursor). Consumed?
    fn editor_paste(&mut self, _text: &str) -> bool { false }
    /// True when the window's add-module folder browser is active (it consumes
    /// all keys, like the config editor).
    fn in_browser(&self) -> bool { false }
    /// Handle a key while the add-module browser is active. Returns the action
    /// the browser resolved (e.g. `AdoptModule`), or `Some(Action::Noop)` when
    /// the key was consumed without resolving anything. `None` when no browser
    /// is open.
    fn browser_key(&mut self, _key: KeyEvent, _hotkeys: &HotkeyConfig) -> Option<Action> { None }
    /// Open the add-module folder browser, starting at `start`.
    fn open_module_browser(&mut self, _start: std::path::PathBuf) {}
    /// True when the window has a modal confirmation dialog open (it consumes
    /// every key, like the config editor and the add-module browser).
    fn in_dialog(&self) -> bool { false }
    /// Handle a key while a modal dialog is open. Returns the action the dialog
    /// resolved (e.g. `SetAutostart`), or `Some(Action::Noop)` when the key was
    /// consumed without resolving anything. `None` when no dialog is open.
    fn dialog_key(&mut self, _key: KeyEvent) -> Option<Action> { None }
    /// Dialog key handling with the configured key map available (Remote Nodes
    /// reuses the config editor's navigation/commit bindings). Defaults to the
    /// plain [`Window::dialog_key`] for windows that do not need the map.
    fn dialog_key_with_hotkeys(
        &mut self,
        key: KeyEvent,
        _hotkeys: &HotkeyConfig,
    ) -> Option<Action> {
        self.dialog_key(key)
    }
    /// Open the autostart confirmation dialog for `module`, targeting the
    /// opposite of its current (`current`) state. Only the modules window
    /// implements it.
    fn open_autostart_dialog(&mut self, _module: String, _current: bool) {}
    /// Open the live-only confirmation dialog for `module`, targeting the
    /// opposite of its current (`current`) state. Only the modules window
    /// implements it.
    fn open_live_only_dialog(&mut self, _module: String, _current: bool) {}
    /// Open the cost (points) editor for `module`, prefilled with `current`.
    fn open_price_dialog(&mut self, _module: String, _current: String) {}
    /// Open the minimum-rank (0-1) editor for `module`, prefilled with `current`.
    fn open_rank_dialog(&mut self, _module: String, _current: String) {}
    /// Open the permissions popup for `module`, prefilled with its current
    /// numeric `authority` and the engine's tier list.
    fn open_authority_dialog(
        &mut self,
        _module: String,
        _current: u32,
        _tiers: Vec<crate::db::AuthorityTier>,
    ) {}
    /// Open the module profiles manager with the current profile snapshot and
    /// every discovered module name (for the membership editor). Only the
    /// modules window implements it.
    fn open_profiles_dialog(
        &mut self,
        _profiles: Vec<crate::db::ProfileStatus>,
        _active: String,
        _module_names: Vec<String>,
    ) {}
    /// Open the database manager dialog. Only the modules window implements it;
    /// the caller fetches `db_info` alongside.
    fn open_db_manager_dialog(&mut self) {}
    /// Open the add-module chooser (Local module / Remote node) in the modules
    /// window.
    fn open_add_menu_dialog(&mut self) {}
    /// Open the Remote Nodes panel in the modules window. The caller fetches
    /// `node_list` alongside.
    fn open_remote_nodes_dialog(&mut self) {}
    /// True while the Remote Nodes panel is open, so the poll set includes
    /// `node_list` for live refreshes.
    fn wants_remote_nodes_poll(&self) -> bool { false }
    /// Feed a successful `node_list` JSON payload into the open Remote Nodes
    /// panel.
    fn apply_remote_node_list(&mut self, _blob: &[u8]) {}
    /// Feed a successful `node_connect` JSON payload into the open Remote Nodes
    /// panel, opening the discovered-module checklist when the response carries
    /// a module catalog.
    fn apply_node_connect_result(&mut self, _blob: &[u8]) {}
    /// Show a result/error line in the open Remote Nodes panel.
    fn set_remote_node_status(&mut self, _message: String, _error: bool) {}
    /// The module whose config the editor most recently saved, if any (cleared
    /// when read). Lets the app warn that the module must be restarted.
    fn take_saved_module(&mut self) -> Option<String> { None }
    /// The engine config keys the editor most recently saved that will NOT
    /// take effect until the engine restarts (cleared on read). The engine
    /// mirror of [`Window::take_saved_module`]: both answer "what did the last
    /// save just invalidate", one per restart unit.
    fn take_saved_engine(&mut self) -> Option<Vec<crate::windows::modules::EngineRestartNote>> { None }
}

/// Cheap fingerprint of the screen's shape. See [`AppState::screen_shape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenShape {
    pub width: u16,
    pub height: u16,
    pub left_width_pct: u16,
    pub top_height_pct: u16,
    pub log_height_pct: u16,
    pub prompts_width_pct: u16,
    pub window_count: usize,
    pub editing: bool,
    pub prompting: bool,
    pub prompt_count: usize,
}

/// The view list exactly as the dropdown displays it, in display order. This is
/// the single source of truth: rendering, navigation and the commit path all
/// index it, so the highlighted row can never drift from the committed view.
fn dropdown_items() -> &'static [crate::bsp::ViewType] {
    static ITEMS: OnceLock<Vec<crate::bsp::ViewType>> = OnceLock::new();
    ITEMS.get_or_init(crate::bsp::ViewType::all_sorted).as_slice()
}

/// State for the per-pane view dropdown (the `[v] view_type` header menu).
#[derive(Debug, Clone, Default)]
pub struct DropdownState {
    /// Whether the dropdown is open, and for which leaf id.
    pub open_for: Option<String>,
    /// The cursor row within the view-type list.
    pub cursor: usize,
}

impl DropdownState {
    /// Open the dropdown for `leaf_id`, keeping the cursor on the leaf's
    /// current view.
    pub fn open(&mut self, leaf_id: &str, current: crate::bsp::ViewType) {
        let idx = dropdown_items().iter().position(|v| *v == current).unwrap_or(0);
        self.open_for = Some(leaf_id.to_string());
        self.cursor = idx;
    }

    pub fn close(&mut self) {
        self.open_for = None;
    }

    pub fn is_open(&self) -> bool {
        self.open_for.is_some()
    }

    /// The view at the highlighted row. The one place the cursor is translated
    /// into a view, so display and commit agree.
    pub fn selected(&self) -> Option<crate::bsp::ViewType> {
        dropdown_items().get(self.cursor).copied()
    }

    /// Move the cursor up one, wrapping.
    pub fn cursor_up(&mut self) {
        let n = dropdown_items().len();
        if n == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = if self.cursor == 0 { n - 1 } else { self.cursor - 1 };
    }

    /// Move the cursor down one, wrapping.
    pub fn cursor_down(&mut self) {
        let n = dropdown_items().len();
        if n == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor + 1) % n;
    }
}

pub struct AppState {
    pub active_window: WindowId,
    /// The BSP layout tree: the source of truth for mounted windows. Each leaf
    /// owns its view's `Box<dyn Window>`; `windows` is gone (was the flat vec).
    pub tree: crate::bsp::LayoutTree,
    /// Open view-type dropdown state (the `[v] view_type` header menu).
    pub dropdown: DropdownState,
    /// Where the BSP layout is persisted (layout.json), saved on quit.
    pub layout_path: Option<std::path::PathBuf>,
    /// Accessibility: whether the F1 help/tooltip modal is open.
    pub help_open: bool,
    /// Whether the "layouts" preset picker is open.
    pub layouts_open: bool,
    /// Cursor row in the layouts picker.
    pub layouts_cursor: usize,
    /// Whether the "shut down the engine as well?" quit prompt is open.
    pub quit_prompt_open: bool,
    /// When the operator quits and chooses NOT to shut down the engine, this is
    /// set so the teardown leaves the supervised engine + modules running.
    pub keep_engine_on_exit: bool,
    /// Accessibility: whether spatial TTS announcements are enabled.
    pub tts_enabled: bool,
    /// The active TTS backend (muted when disabled).
    pub tts: Box<dyn crate::tts::TtsBackend>,
    /// The configured terminal emulator (from the TUI's config.json
    /// `terminal_emulator` key). Empty/None = the system default. Used to open
    /// terminal modules and pop-out windows.
    pub terminal_emulator: Option<String>,
    /// How many held-for-audit rows the engine is asked for (`audit_limit` in
    /// the TUI's own config.json). Read once at startup and used when the audit
    /// poll is built, so the per-window query stays gated but sized to the
    /// operator's setting instead of a hardcoded number.
    pub audit_limit: i32,
    /// The support/donation URL advertised by the autostart pop-up (`support_url`
    /// in the TUI's own config.json). Empty = no URL is shown.
    pub support_url: String,
    /// Whether the autostart support pop-up is open. Modal while open.
    pub support_popup_open: bool,
    /// Whether the `[ Continue ]` button is highlighted.
    pub support_popup_selected: bool,
    /// True once the pop-up has been offered (or dismissed) this session, so a
    /// later connect/event cannot reopen it.
    pub support_popup_shown: bool,
    /// Set by the Ctrl+L escape hatch: repaint every cell on the next frame
    /// instead of diffing, so any visual glitch can be cleared by hand.
    pub force_full_redraw: bool,
    pub stats: GlobalStats,
    pub colors: ColorConfig,
    pub hotkeys: HotkeyConfig,
    pub connected: bool,
    /// The websocket client's stop switch, shared with the client task.
    ///
    /// Raised by `Action::RemoveEngine` AFTER the engine has answered, and read
    /// by `WsClient::run` between connection attempts. It is an
    /// `Arc<AtomicBool>` and not a plain `bool` because the client is moved
    /// into a task while the switch is thrown from the main loop, and because a
    /// client that keeps retrying an engine the operator deliberately removed is
    /// exactly the orphaned pop-out this app has already shipped once (see
    /// `ws_client::DETACHED_GIVE_UP_AFTER`).
    pub engine_detached: Arc<AtomicBool>,
    /// When the outstanding `engine_shutdown` request must be given up on, or
    /// `None` when there is no request in flight. Removal is a two-step
    /// handshake — ask, then read the answer — so the request has to be
    /// remembered until the matching `QueryResult` comes back, and a request
    /// that is never answered must not leave the removal half-done.
    pub pending_engine_removal: Option<Instant>,
    pub layout: LayoutState,
    pub popped_out: HashSet<String>,
    /// Active credential-entry session (driven through the prompt subwindow
    /// instead of a pop-up modal). None when no credential entry is in flight.
    pub credential_session: Option<CredentialSession>,
    /// Active config-editing session (driven through the prompt subwindow).
    /// Module to launch once its credential entry completes (the engine saves
    /// the config, then the TUI supervisor starts the process).
    pub pending_launch: Option<String>,
    /// True once the engine's `set_credentials` QueryResult confirms the save.
    /// The main loop only launches `pending_launch` when this is set, so a
    /// failed credential save never launches the module.
    pub pending_launch_confirmed: bool,
    /// Supervisor-side module lifecycle status: "starting" / "connected" /
    /// "crashed" / "stopped". Merged over the engine-reported status at render.
    pub module_runs: Arc<Mutex<HashMap<String, String>>>,
    /// Approximate resident memory per TUI-managed process group (module name,
    /// plus `"engine"` / `"user-database"`), refreshed by the draw loop's 2s
    /// `ps` sample. External/untracked modules are absent.
    pub module_ram: Arc<Mutex<HashMap<String, u64>>>,
    /// Sender for auto-rebuild requests: a module that crashed unexpectedly is
    /// rebuilt from source (see `rebuild_attempts`). Created by the supervisor.
    pub rebuild_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Consecutive auto-rebuild attempts per module (capped to avoid loops).
    pub rebuild_attempts: Arc<Mutex<HashMap<String, u32>>>,
    /// Sender for runtime-crash events: a module that died AFTER connecting is
    /// recovered by the crash ladder (restart, then rebuild, then rollback).
    pub restart_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Sender for crash-ladder relaunches after the exponential backoff delay
    /// has elapsed. The backoff sleep runs on a background task (never the main
    /// loop), which reports back here with (module, launch mode) when it fires.
    pub retry_tx: Option<tokio::sync::mpsc::UnboundedSender<(String, crate::supervisor::LaunchMode)>>,
    /// Sender for launch results: a background task resolves a module's launch
    /// (possibly building it) and reports back (name, Result<(cmd, args)>).
    /// The main loop spawns the child once it receives the result, so a cold
    /// build never blocks the UI.
    pub launch_tx: Option<tokio::sync::mpsc::UnboundedSender<(String, Result<(String, Vec<String>), String>)>>,
    /// Per-module crash bookkeeping driving the recovery ladder + the
    /// "disable autostart?" prompt.
    pub crash_state: Arc<Mutex<HashMap<String, ModuleCrashState>>>,
    /// Prompts awaiting an answer, rendered as a queue (first = active).
    pub pending_prompt: VecDeque<PendingPrompt>,
    /// Index into `pending_prompt` of the prompt currently focused in the
    /// prompts window (cycled with the left/right arrow keys).
    pub selected_prompt: usize,
    /// Remote-module add requests waiting on TUI-local share-settings prompts.
    pub pending_node_adds: VecDeque<PendingNodeAddModules>,
    /// Monotonic counter for TUI-local prompt ids that need to stay unique
    /// across multiple queued requests.
    pub local_prompt_seq: u64,
    /// When the user last pressed Esc outside a prompt/form (used to detect a
    /// double-Esc quit). Ctrl+C is deliberately NOT bound to quit so that
    /// copy/paste stays safe.
    pub last_esc_press: Option<Instant>,
    /// Lines captured from module stdout/stderr, drained into the log window
    /// each frame (and forwarded to the engine for the timeline database).
    pub module_logs: Arc<Mutex<VecDeque<LogEntry>>>,
    /// When each module last produced an error line (module -> Instant). Used
    /// to surface an "error" status for a still-connected module.
    pub module_errors: Arc<Mutex<HashMap<String, Instant>>>,
    /// When each module was last told to start ("starting"). A module stuck in
    /// "starting" past [`crate::main::STARTUP_FAILED_AFTER`] — without the
    /// engine ever reporting it connected — is surfaced as a terminal
    /// "startup failed" instead of an eternal spinner.
    pub module_started_at: Arc<Mutex<HashMap<String, Instant>>>,
    /// When the engine last reported each module "connected" (module ->
    /// Instant). A connected module whose engine status drops off while the
    /// process stays alive is WEDGED — the process monitor never sees an exit,
    /// so this clock is what lets `sync_module_runs` hand it to the crash
    /// ladder after [`crate::main::STALE_CONNECTED_AFTER`].
    pub module_connected_at: Arc<Mutex<HashMap<String, Instant>>>,
    /// The last error line each module emitted, kept so a "startup failed"
    /// status can explain WHY (the reason a user can act on, instead of
    /// "starting" forever).
    pub module_last_error: Arc<Mutex<HashMap<String, String>>>,
}

/// Per-module recovery state for the crash ladder. A module that survives long
/// enough (>= CRASH_WINDOW_MS connected) resets its consecutive count so a
/// one-off crash goes back to the prebuilt-binary restart path.
#[derive(Debug, Clone, Default)]
pub struct ModuleCrashState {
    pub last_crash_ms: i64,
    pub consecutive: u32,
}

impl ModuleCrashState {
    /// Record a crash and decide how to recover. A module that survived the
    /// full window resets its history (a one-off crash restarts the prebuilt
    /// binary); a repeat crash within the window escalates to a rebuild.
    pub fn record_crash(&mut self, now_ms: i64) -> (bool, u32) {
        if now_ms - self.last_crash_ms >= CRASH_WINDOW_MS {
            self.consecutive = 0;
        }
        self.consecutive += 1;
        self.last_crash_ms = now_ms;
        (self.consecutive >= 2, self.consecutive)
    }
}

/// How long a module must stay crash-free to clear its crash history.
pub const CRASH_WINDOW_MS: i64 = 30 * 60 * 1000;
/// Consecutive crashes before the "disable autostart?" prompt appears.
pub const CONSECUTIVE_CRASH_PROMPT: u32 = 3;
/// Cap for the exponential crash-restart backoff (10 minutes).
pub const CRASH_BACKOFF_MAX_SECS: u32 = 600;

/// Exponential crash-restart backoff: 1s, 2s, 4s, 8s ... capped at
/// `CRASH_BACKOFF_MAX_SECS` (10 min). `consecutive` is the module's crash
/// count within the current window (from `ModuleCrashState::record_crash`).
pub fn crash_backoff(consecutive: u32) -> Duration {
    let shift = (consecutive.saturating_sub(1)).min(10);
    let secs = (1u32 << shift).min(CRASH_BACKOFF_MAX_SECS);
    Duration::from_secs(secs as u64)
}

/// Clamp an anchored overlay (the pane dropdown) into `viewport`.
///
/// The overlay prefers to sit one row below `anchor.y`, at `anchor.x`. When it
/// would run past the viewport's bottom/right edges it is shifted up/left so
/// its far edge stays inside; `x`/`y` are always kept within `viewport`.
/// `None` for a zero-area viewport or overlay.
pub(crate) fn anchored_overlay_rect(
    viewport: Rect,
    anchor: Rect,
    width: u16,
    height: u16,
) -> Option<Rect> {
    if viewport.width == 0 || viewport.height == 0 || width == 0 || height == 0 {
        return None;
    }
    let w = width.min(viewport.width);
    let h = height.min(viewport.height);
    let right = viewport.x.saturating_add(viewport.width);
    let bottom = viewport.y.saturating_add(viewport.height);
    let max_x = right.saturating_sub(w);
    let max_y = bottom.saturating_sub(h);

    let preferred_y = anchor.y.saturating_add(1);
    let y = if preferred_y.saturating_add(h) > bottom {
        max_y
    } else {
        preferred_y.min(max_y)
    }
    .max(viewport.y);

    let x = anchor.x.max(viewport.x).min(max_x);
    Some(Rect { x, y, width: w, height: h })
}

/// A `width` x `height` overlay centered in `viewport`, clamped to its bounds.
/// `None` for a zero-area viewport or overlay.
pub(crate) fn centered_overlay_rect(viewport: Rect, width: u16, height: u16) -> Option<Rect> {
    if viewport.width == 0 || viewport.height == 0 || width == 0 || height == 0 {
        return None;
    }
    let w = width.min(viewport.width);
    let h = height.min(viewport.height);
    let x = viewport.x.saturating_add(viewport.width.saturating_sub(w) / 2);
    let y = viewport.y.saturating_add(viewport.height.saturating_sub(h) / 2);
    Some(Rect { x, y, width: w, height: h })
}

/// The centered rect of the layouts picker (shared by render + mouse hit-test).
pub fn layouts_modal_rect(size: Rect) -> Option<Rect> {
    let names = crate::bsp::preset_names();
    let mut w = 22u16;
    for n in names {
        w = w.max(n.len() as u16 + 4);
    }
    let h = names.len() as u16 + 2;
    centered_overlay_rect(size, w, h)
}

/// The bottom-left "layouts" button rect in the status bar.
pub fn layouts_button_rect(size: Rect) -> Rect {
    Rect {
        x: 0,
        y: size.height.saturating_sub(1),
        width: 9, // " layouts "
        height: 1,
    }
}

/// Word-wrap `text` to at most `max_w` display columns, hard-breaking tokens
/// wider than a line so a long URL can never overflow the pop-up.
fn wrap_display(text: &str, max_w: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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
            let word_w = UnicodeWidthStr::width(word);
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

impl AppState {
    pub fn new(colors: ColorConfig, hotkeys: HotkeyConfig) -> Self {
        let tree = crate::bsp::default_tree();
        let stats = GlobalStats {
            refresh_while_unfocused: crate::supervisor::refresh_while_unfocused(),
            ..Default::default()
        };
        Self {
            active_window: tree.focused_view().window_id(),
            tree,
            dropdown: DropdownState::default(),
            layout_path: None,
            help_open: false,
            layouts_open: false,
            layouts_cursor: 0,
            quit_prompt_open: false,
            keep_engine_on_exit: false,
            tts_enabled: false,
            tts: Box::new(crate::tts::MutedBackend),
            terminal_emulator: None,
            audit_limit: crate::db::DEFAULT_AUDIT_LIMIT,
            support_url: String::new(),
            support_popup_open: false,
            support_popup_selected: false,
            support_popup_shown: false,
            force_full_redraw: false,
            stats,
            colors,
            hotkeys,
            connected: false,
            engine_detached: Arc::new(AtomicBool::new(false)),
            pending_engine_removal: None,
            layout: LayoutState::default(),
            popped_out: HashSet::new(),
            credential_session: None,
            pending_launch: None,
            pending_launch_confirmed: false,
            module_runs: Arc::new(Mutex::new(HashMap::new())),
            module_ram: Arc::new(Mutex::new(HashMap::new())),
            rebuild_tx: None,
            rebuild_attempts: Arc::new(Mutex::new(HashMap::new())),
            restart_tx: None,
            retry_tx: None,
            crash_state: Arc::new(Mutex::new(HashMap::new())),
            launch_tx: None,
            pending_prompt: VecDeque::new(),
            selected_prompt: 0,
            pending_node_adds: VecDeque::new(),
            local_prompt_seq: 0,
            last_esc_press: None,
            module_logs: Arc::new(Mutex::new(VecDeque::new())),
            module_errors: Arc::new(Mutex::new(HashMap::new())),
            module_started_at: Arc::new(Mutex::new(HashMap::new())),
            module_connected_at: Arc::new(Mutex::new(HashMap::new())),
            module_last_error: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[allow(dead_code)]
    pub fn active_window_name(&self) -> &str {
        self.active_window.name()
    }

    /// True once the TUI has deliberately forgotten its engine.
    ///
    /// Every engine-sourced event is dropped from this point on, and the client
    /// task will not dial again: the removal is terminal for this session, and a
    /// client that reconnects to a removed engine is the orphan this crate has
    /// already been bitten by.
    pub fn engine_forgotten(&self) -> bool {
        self.engine_detached.load(Ordering::SeqCst)
    }

    /// Raise the stop switch, so the websocket client stops reconnecting.
    pub fn detach_engine(&mut self) {
        self.engine_detached.store(true, Ordering::SeqCst);
    }

    /// A cheap fingerprint of everything that changes the SHAPE of the screen
    /// rather than its contents: terminal size, the draggable layout
    /// percentages, which window set is mounted, which window is focused, and
    /// whether a config editor is taking over the modules pane.
    ///
    /// ratatui only repaints cells that differ from the previous frame, so a
    /// window that has just moved or grown can leave stale cells from wherever
    /// it used to be. Comparing this between frames lets the draw loop detect
    /// "the screen just changed shape" and force a full repaint instead of a
    /// diff — which is both the fix and a general safety net for any future
    /// layout glitch.
    pub fn screen_shape(&self, width: u16, height: u16) -> ScreenShape {
        ScreenShape {
            width,
            height,
            left_width_pct: self.layout.left_width_pct,
            top_height_pct: self.layout.top_height_pct,
            log_height_pct: self.layout.log_height_pct,
            prompts_width_pct: self.layout.prompts_width_pct,
            window_count: self.tree.leaf_order().len(),
            // The config editor AND the add-module browser both take over a
            // window with variable-height content; treating either as a shape
            // change forces a clean repaint when it opens or closes.
            editing: self.tree.any_window(|w| w.in_editor() || w.in_browser()),
            prompting: self.credential_session.is_some(),
            prompt_count: self.pending_prompt.len(),
        }
    }

    /// Whether the next frame must be a FULL repaint rather than a diff.
    ///
    /// True when the screen's shape changed since the last drawn frame, or when
    /// the Ctrl+L escape hatch was raised. This is the single decision point, so
    /// the draw loop and the tests cannot disagree about it.
    pub fn needs_full_repaint(&self, shape: ScreenShape, last: Option<ScreenShape>) -> bool {
        self.force_full_redraw || last != Some(shape)
    }

    /// Tick count per half-cycle of the PAUSED indicator's flash. The draw
    /// loop's `redraw` ticker fires every 100ms, so 6 ticks ≈ 0.6s per phase
    /// (a ~0.8Hz flash: slow enough to read as text, fast enough to catch out
    /// of the corner of your eye).
    pub const PAUSE_FLASH_TICKS: u32 = 6;

    /// Whether the PAUSED indicator is in its visible phase for redraw `tick`.
    ///
    /// Deliberately NOT part of [`ScreenShape`]. The shape fingerprint exists to
    /// force `terminal.clear()` when the screen's geometry moves, and a blink
    /// moves no geometry — it changes the glyphs of one span in an existing row.
    /// ratatui's diff already emits exactly those cells, and the `redraw` ticker
    /// already produces a frame every 100ms, so the flash rides that repaint
    /// tick for free. Folding the phase into the shape would instead clear and
    /// repaint the ENTIRE terminal twice a second to change a few characters.
    pub fn pause_flash_on(tick: u32) -> bool {
        (tick / Self::PAUSE_FLASH_TICKS).is_multiple_of(2)
    }

    /// Tick count per half-cycle of the "waiting for prompt" row flash. The
    /// draw loop's redraw ticker fires every 100ms, so 5 ticks is a 1 Hz
    /// full on/off cycle (500ms on, 500ms off).
    pub const PROMPT_FLASH_TICKS: u32 = 5;

    /// Whether a module waiting for a prompt is in its lit phase for redraw
    /// `tick`. Like [`Self::pause_flash_on`], this is deliberately NOT part of
    /// [`ScreenShape`]: it changes cell backgrounds, not geometry.
    pub fn prompt_flash_on(tick: u32) -> bool {
        (tick / Self::PROMPT_FLASH_TICKS).is_multiple_of(2)
    }

    /// Whether any blink is currently on screen. The draw loop only needs its
    /// fine-grained phase cadence while one of these is visible; when nothing is
    /// blinking it can sleep until the next slow housekeeping deadline.
    ///
    /// A conservative superset is fine: the pipeline's PAUSED indicator, a
    /// module "waiting for prompt" row, and prompt-only markers all blink, and
    /// every one of them is a consequence of `pipeline_paused` or a pending
    /// prompt. Over-reporting costs at most a few extra redraws.
    pub fn blink_active(&self) -> bool {
        self.stats.pipeline_paused || !self.pending_prompt.is_empty()
    }

    pub fn handle_global_key(&mut self, key: KeyEvent) -> Option<Action> {
        if let Some(action) = self.hotkeys.global_action(&key) {
            match action {
                Action::FocusLeft | Action::FocusUp | Action::FocusPrev => {
                    self.tree.focus_prev();
                    self.sync_active_window();
                    self.announce_focus();
                    return Some(Action::Noop);
                }
                Action::FocusRight | Action::FocusDown | Action::FocusNext => {
                    self.tree.focus_next();
                    self.sync_active_window();
                    self.announce_focus();
                    return Some(Action::Noop);
                }
                Action::Quit => return Some(Action::Quit),
                // A global action that the engine/supervisor performs (e.g. the
                // pipeline pause toggle, pane split/join). Handed back to the
                // caller, which runs it through the same dispatch path as a
                // window action — a global binding must work from ANY focused
                // window.
                Action::TogglePipelinePause => return Some(Action::TogglePipelinePause),
                Action::ToggleStreamLive => return Some(Action::ToggleStreamLive),
                // Pane management: split/join work from any focused pane, so
                // they are forwarded for dispatch like the pause toggle.
                Action::SplitVertical => return Some(Action::SplitVertical),
                Action::SplitHorizontal => return Some(Action::SplitHorizontal),
                Action::JoinPanes => return Some(Action::JoinPanes),
                // Shift+T (window toggle): open the view-type dropdown for
                // the focused pane, from any window.
                Action::WindowToggle => return Some(Action::WindowToggle),
                // Every other global action (pop-out, new-module browser,
                // config editors, ...) is dispatched by the caller from any
                // focused window.
                _ => return Some(action.clone()),
            }
        }
        None
    }

    pub fn get_window_mut(&mut self, id: WindowId) -> Option<&mut Box<dyn Window>> {
        // Prefer the FOCUSED leaf when it hosts this view: with two panes of
        // the same view mounted, the focused one is the one the operator is
        // acting on. `window_mut_by_id` (first-match) stays the fallback.
        if id == self.active_window && self.tree.focused_window().is_some() {
            return self.tree.focused_window();
        }
        self.tree.window_mut_by_id(id)
    }

    /// Immutable mirror of [`AppState::get_window_mut`]: prefer the focused
    /// leaf when it hosts `id`, else fall back to the first leaf that does.
    pub fn window_by_id(&self, id: WindowId) -> Option<&dyn Window> {
        if id == self.active_window {
            if let Some(w) = self.tree.focused_window_ref() {
                return Some(w);
            }
        }
        self.tree.window_by_id(id)
    }

    /// Sync `active_window` from the tree's focused leaf, so code that still
    /// reads the old single-id (status bar, render loop, prompt routing) sees
    /// the focused view.
    pub fn sync_active_window(&mut self) {
        self.active_window = self.tree.focused_view().window_id();
    }

    /// Confirm the open view dropdown: close it and mount the highlighted view
    /// in the leaf it was opened for. Returns false (changing nothing) when no
    /// dropdown is open.
    ///
    /// The highlighted view comes from [`DropdownState::selected`], which uses
    /// the same ordered list as the renderer, so the committed view is exactly
    /// the one the operator saw highlighted.
    pub fn confirm_dropdown(&mut self) -> bool {
        let Some(leaf_id) = self.dropdown.open_for.clone() else {
            return false;
        };
        let Some(choice) = self.dropdown.selected() else {
            self.dropdown.close();
            return false;
        };
        self.dropdown.close();
        self.tree.swap_view_by_id(&leaf_id, choice);
        self.sync_active_window();
        true
    }

    /// Enable/disable spatial TTS announcements. Returns the new state.
    pub fn toggle_tts(&mut self) -> bool {
        self.tts_enabled = !self.tts_enabled;
        if self.tts_enabled {
            self.tts = crate::tts::default_backend();
            self.tts.speak("Accessibility mode enabled.");
        } else {
            self.tts = Box::new(crate::tts::MutedBackend);
        }
        self.tts_enabled
    }

    /// Announce the focused pane's structural context ("Subwindow focused.
    /// Position: Top Left. Current tool: Logs. Press F1 for actions."). Called
    /// on every focus move when TTS is enabled.
    pub fn announce_focus(&mut self) {
        if !self.tts_enabled {
            return;
        }
        let view = self.tree.focused_view();
        let (row, col) = match self.tree.focused_rect() {
            Some(rect) => {
                // A cheap positional label: left/right + top/bottom by the
                // leaf's center relative to the screen. The rect is in terminal
                // cells; the screen size is captured at compute time.
                let left = rect.x < 40;
                let top = rect.y < 12;
                (if top { "Top" } else { "Bottom" }, if left { "Left" } else { "Right" })
            }
            None => ("", ""),
        };
        let text = format!(
            "Subwindow focused. Position: {} {}. Current tool: {}. Press F1 for actions.",
            row, col, view.name()
        );
        self.tts.speak(&text);
    }

    /// Open the F1 accessibility help modal and announce it.
    pub fn open_help(&mut self) {
        self.help_open = true;
        self.tts.speak("Accessibility help. Press Escape to close.");
    }

    /// Close the F1 help modal, speaking a return-to-context confirmation.
    pub fn close_help(&mut self) {
        self.help_open = false;
        self.tts.speak("Context closed, returning to editor.");
    }

    /// Open the layouts preset picker.
    pub fn open_layouts(&mut self) {
        self.layouts_open = true;
        self.layouts_cursor = 0;
    }

    pub fn close_layouts(&mut self) {
        self.layouts_open = false;
    }

    /// Open the "shut down the engine as well?" quit confirmation.
    pub fn open_quit_prompt(&mut self) {
        self.quit_prompt_open = true;
    }

    /// Apply preset layout `idx` to the tree. Returns false for a bad index.
    pub fn apply_layout_preset(&mut self, idx: usize) -> bool {
        match crate::bsp::preset_tree(idx) {
            Some(tree) => {
                self.tree = tree;
                self.sync_active_window();
                true
            }
            None => false,
        }
    }

    /// The autostart support note shown once per TUI session.
    pub const SUPPORT_MESSAGE: &'static str = "Hi there, thank you for using Cockatiel! I've worked very hard on this and want to support it as long as I can! Because we're not charging money for it, we rely on donations — please continue subscribing or donating";

    /// Open the support pop-up with the button unselected.
    pub fn open_support_popup(&mut self) {
        self.support_popup_open = true;
        self.support_popup_selected = false;
    }

    /// Close the support pop-up and clear its selection.
    pub fn dismiss_support_popup(&mut self) {
        self.support_popup_open = false;
        self.support_popup_selected = false;
    }

    /// Offer the support pop-up on the first engine connect of the session.
    ///
    /// Only the embedded TUI shows it (a single-leaf pop-out layout is a
    /// detached window), and only once: the `shown` latch means a dismissed
    /// pop-up is never reopened by a later event or reconnect.
    pub fn maybe_open_support_popup_on_connect(&mut self, first_connect: bool) -> bool {
        if !first_connect || self.support_popup_shown || self.support_popup_open {
            return false;
        }
        if self.tree.leaf_order().len() <= 1 {
            return false;
        }
        self.support_popup_shown = true;
        self.open_support_popup();
        true
    }

    /// Consume a key while the support pop-up is open. Returns true when the
    /// pop-up was open (so the key never reaches the rest of the TUI).
    pub fn support_popup_key(&mut self, key: KeyEvent) -> bool {
        if !self.support_popup_open {
            return false;
        }
        match key.code {
            KeyCode::Down | KeyCode::Tab => self.support_popup_selected = true,
            KeyCode::Up => self.support_popup_selected = false,
            KeyCode::Enter if self.support_popup_selected => self.dismiss_support_popup(),
            KeyCode::Esc => self.dismiss_support_popup(),
            _ => {}
        }
        true
    }

    /// Consume a left-click while the support pop-up is open: any click
    /// dismisses it. Returns false when the pop-up was not open.
    pub fn support_popup_click(&mut self) -> bool {
        if !self.support_popup_open {
            return false;
        }
        self.dismiss_support_popup();
        true
    }

    /// The leaf whose rectangle contains `(x, y)`, if any. Leaves are checked
    /// against their computed rects (the header row is row `rect.y`).
    pub fn leaf_at_point(&self, x: u16, y: u16) -> Option<(String, bool)> {
        // Returns (leaf_id, is_header): is_header = the click was on row 0 of
        // that leaf (the `[v] view_type` strip).
        for (id, _, rect, _) in self.tree.leaves() {
            if rect.intersects(ratatui::layout::Rect { x, y, width: 1, height: 1 }) {
                return Some((id, y == rect.y));
            }
        }
        None
    }

    /// The pane-header control under `(x, y)`, resolved against the CLICKED
    /// leaf (not the focused one). Only a header row of a pane tall enough to
    /// have one (`height >= 2`) counts, and `[x]` is omitted when the tree has
    /// a single leaf.
    pub fn pane_header_button_under(
        &self,
        x: u16,
        y: u16,
    ) -> Option<(String, PaneHeaderButton)> {
        let (leaf_id, is_header) = self.leaf_at_point(x, y)?;
        if !is_header {
            return None;
        }
        let rect = self.tree.leaf_rect_by_id(&leaf_id)?;
        if rect.height < 2 {
            return None;
        }
        let area = Rect { x: rect.x, y: rect.y, width: rect.width, height: 1 };
        let allow_close = self.tree.leaf_order().len() > 1;
        let button = pane_header_button_at(pane_header_controls_area(area), x, y, allow_close)?;
        Some((leaf_id, button))
    }

    /// Compute the BSP layout and render every leaf into `frame`.
    ///
    /// `single` = detached pop-out mode: one leaf takes the full main area.
    /// Each leaf renders a 1-row `[v] view_type` header strip above its window;
    /// the dropdown, when open, is drawn as an overlay on top.
    pub fn render_windows(
        &mut self,
        frame: &mut ratatui::Frame,
        size: ratatui::layout::Rect,
        single: bool,
    ) {
        self.tree.compute(size);
        // Collect the leaf windows + rects first so the borrow of `self.tree`
        // (immutable for rects) and the mutable per-window render don't clash.
        // We render through a DFS that finds each leaf by path.
        let mut stack: Vec<(Vec<usize>, ratatui::layout::Rect)> = vec![(vec![], size)];
        while let Some((path, area)) = stack.pop() {
            // Ask the tree what is at this path WITHOUT keeping a borrow, so we
            // can later take the leaf's window mutably.
            match self.tree.split_at(&path) {
                Some((axis, ratio)) => {
                    let (a_rect, b_rect) = crate::bsp::split_rects(axis, ratio, area);
                    let mut pa = path.clone();
                    pa.push(0);
                    let mut pb = path.clone();
                    pb.push(1);
                    stack.push((pb, b_rect));
                    stack.push((pa, a_rect));
                }
                None => {
                    // A leaf (or empty): render its window into the area.
                    let area = if single {
                        ratatui::layout::Rect {
                            x: size.x,
                            y: size.y,
                            width: size.width,
                            height: size.height.saturating_sub(1),
                        }
                    } else {
                        area
                    };
                    let (id, view, is_active) = match self.tree.leaf_info_at(&path) {
                        Some(info) => info,
                        None => continue,
                    };

                    // Reserve a 1-row header for the `[v] view_type` strip.
                    let (header_area, content_area) = if area.height >= 2 {
                        (
                            ratatui::layout::Rect { x: area.x, y: area.y, width: area.width, height: 1 },
                            ratatui::layout::Rect { x: area.x, y: area.y + 1, width: area.width, height: area.height - 1 },
                        )
                    } else {
                        (ratatui::layout::Rect::default(), area)
                    };

                    if header_area.height == 1 {
                        self.render_pane_header(frame, header_area, &id, view, is_active);
                    }

                    // Take the window only after the header render, so the
                    // immutable `self` borrow is done.
                    let window = match self.tree.window_mut_by_path(&path) {
                        Some(w) => w,
                        None => continue,
                    };
                    window.set_prompt_selected(self.selected_prompt);
                    window.render(
                        content_area,
                        frame.buffer_mut(),
                        is_active,
                        &self.stats,
                        &self.colors,
                        &self.hotkeys,
                        self.pending_prompt.make_contiguous(),
                    );
                }
            }
        }

        // Draw the open dropdown as an overlay, last so it sits on top.
        if !single {
            self.render_dropdown(frame, size);
            if self.help_open {
                self.render_help_modal(frame, size);
            }
            if self.support_popup_open {
                self.render_support_popup(frame, size);
            }
            if self.layouts_open {
                self.render_layouts_modal(frame, size);
            }
            if self.quit_prompt_open {
                self.render_quit_prompt(frame, size);
            }
        }
    }

    /// Render the "shut down the engine as well?" quit prompt.
    fn render_quit_prompt(&self, frame: &mut ratatui::Frame, size: ratatui::layout::Rect) {
        use ratatui::style::{Color, Style};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};
        let widest = "Shut down the engine as well? (y/n, Esc to cancel)".len() as u16;
        let Some(area) = centered_overlay_rect(size, widest + 4, 6) else { return };
        frame.buffer_mut().set_style(area, Style::default().bg(Color::Black));
        Clear.render(area, frame.buffer_mut());
        let text = vec![
            Line::from(Span::styled("Shut down the engine as well?", Style::default().fg(Color::Yellow))),
            Line::from(Span::styled("[y] yes — stop the engine + modules", Style::default().fg(Color::Green))),
            Line::from(Span::styled("[n] no — leave them running", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("Esc to cancel", Style::default().fg(Color::DarkGray))),
        ];
        let block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().bg(Color::Black))
            .title(" quit ")
            .border_style(Style::default().fg(Color::Cyan));
        Paragraph::new(text).block(block).render(area, frame.buffer_mut());
    }

    /// Render the layouts preset picker (a centered list).
    fn render_layouts_modal(&self, frame: &mut ratatui::Frame, size: ratatui::layout::Rect) {
        use ratatui::style::{Color, Modifier, Style};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};
        let Some(area) = layouts_modal_rect(size) else { return };
        frame.buffer_mut().set_style(area, Style::default().bg(Color::Black));
        Clear.render(area, frame.buffer_mut());
        let names = crate::bsp::preset_names();
        let mut lines: Vec<Line> = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let sel = i == self.layouts_cursor;
            let style = if sel {
                Style::default().fg(Color::Black).bg(Color::White).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White).bg(Color::Black)
            };
            lines.push(Line::from(Span::styled(format!(" {} ", name), style)));
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().bg(Color::Black))
            .title(" layouts ")
            .border_style(Style::default().fg(Color::Cyan));
        Paragraph::new(lines).block(block).render(area, frame.buffer_mut());
    }

    /// Render the autostart support pop-up: a centered bordered modal with the
    /// wrapped note, an optional URL, the `[ Continue ]` button and a hint.
    /// Drawn last so it is above the dropdown and help modal.
    fn render_support_popup(&self, frame: &mut ratatui::Frame, size: ratatui::layout::Rect) {
        use ratatui::style::{Color, Modifier, Style};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};

        let width = size.width.min(64);
        let inner_w = width.saturating_sub(4) as usize;
        if width == 0 || inner_w == 0 {
            return;
        }

        let mut lines: Vec<Line<'static>> = wrap_display(Self::SUPPORT_MESSAGE, inner_w)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, Style::default().fg(Color::White))))
            .collect();

        let url = self.support_url.trim();
        if !url.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("at {url}"),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::UNDERLINED),
            )));
        }

        lines.push(Line::from(""));
        let button_style = if self.support_popup_selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Cyan)
        };
        lines.push(Line::from(Span::styled("[ Continue ]", button_style)));
        lines.push(Line::from(Span::styled(
            "click anywhere or ↓ then enter",
            Style::default().fg(Color::DarkGray),
        )));

        let height = (lines.len() as u16).saturating_add(2);
        let Some(area) = centered_overlay_rect(size, width, height) else { return };
        // Opaque background: a popup must never let the pane text bleed
        // through, especially over a busy chat/list behind it.
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(Color::Black));
        Clear.render(area, frame.buffer_mut());
        let block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().bg(Color::Black))
            .title(" support cockatiel ")
            .border_style(Style::default().fg(Color::Cyan));
        Paragraph::new(lines).block(block).render(area, frame.buffer_mut());
    }

    /// Render the F1 accessibility help modal (a bordered box describing the
    /// focused view + available controls). ESC closes it.
    fn render_help_modal(&self, frame: &mut ratatui::Frame, size: ratatui::layout::Rect) {
        use ratatui::style::{Color, Style};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, Borders, Paragraph, Widget};
        let view = self.tree.focused_view();
        let depth = self.tree.focus.len();
        let text = vec![
            Line::from(Span::styled("ACCESSIBILITY HELP & ACTIONS (Press ESC to close)", Style::default().fg(Color::Yellow))),
            Line::from(Span::styled(format!("You are currently interacting with: [{}].", view.name()), Style::default())),
            Line::from(Span::styled(format!("Layout tree depth: {} pane(s) active.", depth.max(1)), Style::default())),
            Line::from(Span::styled("Available controls:", Style::default())),
            Line::from(Span::styled("  Ctrl+T:  pop out the focused pane", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  Ctrl+W:  close this pane into its sibling", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  Ctrl+V:  split this view vertically", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  Ctrl+H:  split this view horizontally", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  Ctrl+Alt+arrows: resize this pane", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  prompts: Ctrl+O open link · Ctrl+Y copy link", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  header:  [T] popout · [h] split-h · [v] split-v · [x] close", Style::default().fg(Color::Cyan))),
        ];
        let w = text.iter().map(|l| l.width()).max().unwrap_or(30) as u16 + 4;
        let h = text.len() as u16 + 2;
        let Some(area) = centered_overlay_rect(size, w, h) else { return };
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(Color::Black));
        use ratatui::widgets::Clear;
        Clear.render(area, frame.buffer_mut());
        let block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().bg(Color::Black))
            .border_style(Style::default().fg(Color::Yellow));
        Paragraph::new(text).block(block).render(area, frame.buffer_mut());
    }

    /// Render a leaf's `[v] view_type` header strip.
    fn render_pane_header(
        &self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        _leaf_id: &str,
        view: crate::bsp::ViewType,
        is_active: bool,
    ) {
        use ratatui::style::{Color, Modifier, Style};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Paragraph, Widget};
        let bg = if is_active { self.colors.primary } else { Color::DarkGray };
        // Solid title bar: fill the whole header row before text/buttons so
        // adjacent pane headers read as separate bars, not floating labels.
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(bg));
        let allow_close = self.tree.leaf_order().len() > 1;
        let controls = pane_header_controls(pane_header_controls_area(area), allow_close);
        let controls_start = controls
            .first()
            .map(|(_, rect)| rect.x)
            .unwrap_or_else(|| area.x.saturating_add(area.width));
        let label_width = controls_start
            .saturating_sub(area.x)
            .min(area.width);

        // The label never draws under the buttons: it is clipped to the cells
        // to the left of the first control, with an ellipsis when it does not
        // fit. The leading ` [v] ` affordance is preserved as long as there is
        // room for it.
        if label_width > 0 {
            let spans = vec![
                Span::styled("  [v] ", Style::default().fg(Color::Black).bg(bg).add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {} ", view.name()), Style::default().fg(Color::Black).bg(bg)),
            ];
            let clipped = clip_header_spans(spans, label_width, bg);
            let label_area = Rect { x: area.x, y: area.y, width: label_width, height: 1 };
            Paragraph::new(Line::from(clipped)).render(label_area, frame.buffer_mut());
        }

        let button_style = Style::default()
            .fg(Color::Black)
            .bg(bg)
            .add_modifier(Modifier::BOLD);
        for (button, rect) in controls {
            let text = Line::from(Span::styled(button.label(), button_style));
            Paragraph::new(text).render(rect, frame.buffer_mut());
        }
    }

    /// The open view-type dropdown's rect for a viewport. Shared by the
    /// renderer and mouse dismissal so click-outside uses the exact same box.
    pub fn dropdown_rect(&self, size: ratatui::layout::Rect) -> Option<ratatui::layout::Rect> {
        let leaf_id = self.dropdown.open_for.as_ref()?;
        let rect = self.tree.leaf_rect_by_id(leaf_id)?;
        let items = dropdown_items();
        let mut width = 12u16;
        for v in items {
            width = width.max(v.name().len() as u16 + 4);
        }
        width = width.max("select:  <confirm> ".len() as u16 + 4);
        let height = items.len() as u16 + 2;
        anchored_overlay_rect(size, rect, width, height)
    }

    /// Whether `(x, y)` is inside the open dropdown. False when closed or the
    /// anchor no longer exists.
    pub fn dropdown_contains(&self, size: ratatui::layout::Rect, x: u16, y: u16) -> bool {
        self.dropdown_rect(size)
            .map(|r| {
                x >= r.x
                    && x < r.x.saturating_add(r.width)
                    && y >= r.y
                    && y < r.y.saturating_add(r.height)
            })
            .unwrap_or(false)
    }

    /// Render the open view-type dropdown, positioned 1 line below the focused
    /// leaf's header, shifted left if it would go off-screen.
    fn render_dropdown(&self, frame: &mut ratatui::Frame, size: ratatui::layout::Rect) {
        let Some(leaf_id) = &self.dropdown.open_for else { return };
        let items = dropdown_items();
        let Some(area) = self.dropdown_rect(size) else { return };

        // Draw a bordered box with the items, current on `> view` highlighted.
        // The whole dropdown gets an opaque BLACK background so the text is
        // readable regardless of what pane sits behind it (a transparent
        // dropdown lets the pane's own text bleed through).
        use ratatui::style::{Color, Style};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};
        frame.buffer_mut().set_style(area, Style::default().bg(Color::Black));
        Clear.render(area, frame.buffer_mut());
        let mut lines: Vec<Line> = Vec::new();
        for (i, v) in items.iter().enumerate() {
            let selected = i == self.dropdown.cursor;
            let marker = if selected { ">" } else { " " };
            let style = if selected {
                Style::default().fg(Color::Black).bg(Color::White)
            } else {
                Style::default().fg(Color::White).bg(Color::Black)
            };
            let mut spans = vec![Span::styled(format!("{} ", marker), style), Span::styled(v.name().to_string(), style)];
            if *v == self.tree.view_at(leaf_id).unwrap_or(crate::bsp::ViewType::Logs) {
                spans.push(Span::styled(" *", Style::default().fg(Color::DarkGray).bg(Color::Black)));
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::from(Span::styled("select:  <confirm>", Style::default().fg(Color::DarkGray).bg(Color::Black))));
        lines.push(Line::from(Span::styled("exit:    <deny>", Style::default().fg(Color::DarkGray).bg(Color::Black))));
        let block = Block::default().borders(Borders::ALL).style(Style::default().bg(Color::Black));
        Paragraph::new(lines).block(block).render(area, frame.buffer_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare state: `handle_global_key` only reads the key map, so these tests
    /// need no mounted windows.
    fn state() -> AppState {
        AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        )
    }

    #[test]
    fn dropdown_opens_on_the_current_view_and_moves() {
        let mut d = DropdownState::default();
        assert!(!d.is_open());
        d.open("leaf-1", crate::bsp::ViewType::Logs);
        assert!(d.is_open());
        // Cursor starts on the leaf's current view.
        let idx = crate::bsp::ViewType::all_sorted().iter().position(|v| *v == crate::bsp::ViewType::Logs).unwrap();
        assert_eq!(d.cursor, idx);
        // Moves wrap around.
        d.cursor_down();
        assert_eq!(d.cursor, (idx + 1) % crate::bsp::ViewType::all_sorted().len());
        d.cursor_up();
        assert_eq!(d.cursor, idx);
        d.close();
        assert!(!d.is_open());
    }

    /// A state with a single leaf showing `view`, so a dropdown confirmation
    /// has exactly one pane to act on.
    fn state_with_single_leaf(view: crate::bsp::ViewType) -> AppState {
        let mut s = state();
        s.tree = crate::bsp::LayoutTree {
            root: Box::new(crate::bsp::Node::Leaf(crate::bsp::LeafNode {
                id: "pane".to_string(),
                content: crate::bsp::LeafContent {
                    view,
                    window: crate::bsp::make_window(view),
                },
                rect: ratatui::layout::Rect::default(),
            })),
            focus: vec![],
            dragging: None,
            drag_start: None,
        };
        s.active_window = view.window_id();
        s
    }

    /// Regression for backlog #8: the renderer/navigation used `all_sorted`
    /// while the commit path indexed `all()`, so confirming without moving
    /// silently switched the pane to a different view. Opening and confirming
    /// immediately must leave every view exactly where it was.
    #[test]
    fn confirming_without_moving_keeps_every_view() {
        for view in crate::bsp::ViewType::all() {
            let mut s = state_with_single_leaf(*view);
            s.dropdown.open("pane", *view);
            assert!(s.confirm_dropdown(), "confirm must report a change for {view:?}");
            assert!(!s.dropdown.is_open(), "confirm must close the dropdown");
            assert_eq!(s.tree.view_at("pane"), Some(*view), "confirming without moving changed {view:?}");
        }
    }

    /// The cursor always resolves through the displayed order, both down and
    /// up, including the wrap-around ends.
    #[test]
    fn selected_matches_the_displayed_order_while_moving() {
        let mut d = DropdownState::default();
        d.open("pane", crate::bsp::ViewType::Logs);
        let items = dropdown_items();
        for _ in 0..items.len() {
            assert_eq!(d.selected(), Some(items[d.cursor]));
            d.cursor_down();
        }
        for _ in 0..items.len() {
            assert_eq!(d.selected(), Some(items[d.cursor]));
            d.cursor_up();
        }
        d.cursor_down();
        assert_eq!(d.selected(), Some(items[d.cursor]));
    }

    /// Regression for backlog #8: from `logs`, moving down highlights the
    /// next entry in the DISPLAYED (alphabetical) order; Enter must commit
    /// that, not the old `all()[cursor]` result.
    #[test]
    fn enter_commits_the_highlighted_view() {
        let expected = crate::bsp::ViewType::all_sorted()
            .into_iter()
            .skip_while(|v| *v != crate::bsp::ViewType::Logs)
            .nth(1)
            .expect("logs has a successor");
        let mut s = state_with_single_leaf(crate::bsp::ViewType::Logs);
        s.dropdown.open("pane", crate::bsp::ViewType::Logs);
        s.dropdown.cursor_down();
        assert_eq!(s.dropdown.selected(), Some(expected));
        assert!(s.confirm_dropdown());
        assert_eq!(s.tree.view_at("pane"), Some(expected));
        assert_eq!(s.active_window, expected.window_id());
    }

    #[test]
    fn confirm_is_a_noop_when_the_dropdown_is_closed() {
        let mut s = state_with_single_leaf(crate::bsp::ViewType::Logs);
        assert!(!s.confirm_dropdown());
        assert_eq!(s.tree.view_at("pane"), Some(crate::bsp::ViewType::Logs));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, crossterm::event::KeyModifiers::empty())
    }

    fn render_state(s: &mut AppState, w: u16, h: u16) -> String {
        let area = ratatui::layout::Rect::new(0, 0, w, h);
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.render_windows(f, area, false)).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in buf.area.y..buf.area.y + buf.area.height {
            for x in buf.area.x..buf.area.x + buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn support_popup_renders_the_note_and_button_and_is_keyboard_dismissable() {
        let mut s = state();
        s.open_support_popup();
        let text = render_state(&mut s, 80, 24);
        assert!(text.contains("support cockatiel"), "{text}");
        assert!(text.contains("thank you for using Cockatiel"), "{text}");
        assert!(text.contains("[ Continue ]"), "{text}");

        // Down focuses Continue; Enter activates it.
        assert!(s.support_popup_key(key(KeyCode::Down)));
        assert!(s.support_popup_selected);
        assert!(s.support_popup_key(key(KeyCode::Enter)));
        assert!(!s.support_popup_open);
        assert!(!s.support_popup_selected);

        // Enter alone (unselected) must not dismiss.
        s.open_support_popup();
        assert!(s.support_popup_key(key(KeyCode::Enter)));
        assert!(s.support_popup_open, "Enter without selecting Continue must be consumed, not activate");

        // Up clears the selection; Esc dismisses.
        assert!(s.support_popup_key(key(KeyCode::Down)));
        assert!(s.support_popup_key(key(KeyCode::Up)));
        assert!(!s.support_popup_selected);
        assert!(s.support_popup_key(key(KeyCode::Esc)));
        assert!(!s.support_popup_open);
    }

    #[test]
    fn support_popup_click_dismisses_only_when_open() {
        let mut s = state();
        assert!(!s.support_popup_click());
        s.open_support_popup();
        assert!(s.support_popup_click());
        assert!(!s.support_popup_open);
        assert!(!s.support_popup_selected);
    }

    #[test]
    fn support_popup_is_absent_when_closed() {
        let mut s = state();
        let text = render_state(&mut s, 80, 24);
        assert!(!text.contains("support cockatiel"), "{text}");
        assert!(!text.contains("[ Continue ]"), "{text}");
    }

    #[test]
    fn support_popup_shows_the_url_when_configured_and_still_renders_without_one() {
        let mut s = state();
        s.open_support_popup();
        let text = render_state(&mut s, 80, 24);
        assert!(text.contains("thank you for using Cockatiel"), "{text}");
        assert!(!text.contains("at https://"), "{text}");

        s.support_url = "https://example.com/donate".to_string();
        let text = render_state(&mut s, 80, 24);
        assert!(text.contains("at https://example.com/donate"), "{text}");
    }

    #[test]
    fn support_popup_renders_in_a_tiny_viewport_without_panicking() {
        let mut s = state();
        s.support_url = "https://example.com/a/very/long/donation/path/that/must/wrap".to_string();
        s.open_support_popup();
        let _ = render_state(&mut s, 20, 8);
    }

    #[test]
    fn support_popup_opens_once_on_first_connect_and_never_reopens_after_dismissal() {
        let mut s = state();
        assert!(s.tree.leaf_order().len() > 1);
        assert!(s.maybe_open_support_popup_on_connect(true));
        assert!(s.support_popup_open);
        assert!(!s.maybe_open_support_popup_on_connect(true), "must not open twice");

        s.dismiss_support_popup();
        assert!(!s.maybe_open_support_popup_on_connect(true), "a later connect must not reopen it");
        assert!(!s.support_popup_open);
        assert!(!s.maybe_open_support_popup_on_connect(false));
    }

    #[test]
    fn support_popup_is_not_shown_in_a_single_leaf_pop_out() {
        let mut s = state_with_single_leaf(crate::bsp::ViewType::Logs);
        assert!(!s.maybe_open_support_popup_on_connect(true));
        assert!(!s.support_popup_open);
    }

    #[test]
    fn leaf_at_point_returns_header_flag() {
        let mut s = state();
        s.tree.compute(ratatui::layout::Rect { x: 0, y: 0, width: 120, height: 40 });
        // The info leaf is the top-left; its header is row 0.
        let hit = s.leaf_at_point(5, 0);
        assert!(hit.is_some());
        let (_, is_header) = hit.unwrap();
        assert!(is_header, "row 0 of a leaf is its header strip");
        let hit_body = s.leaf_at_point(5, 5);
        assert!(hit_body.is_some());
        let (_, is_header) = hit_body.unwrap();
        assert!(!is_header, "a row below the header is not the header");
    }

    #[test]
    fn split_and_join_global_keys_dispatch() {
        // The pane-management hotkeys must be returned for dispatch from any
        // focused pane (they were silently swallowed by the `_ => {}` arm).
        let mut s = state();
        let split_v = KeyEvent::new(crossterm::event::KeyCode::Char('v'), crossterm::event::KeyModifiers::CONTROL);
        let split_h = KeyEvent::new(crossterm::event::KeyCode::Char('h'), crossterm::event::KeyModifiers::CONTROL);
        let join = KeyEvent::new(crossterm::event::KeyCode::Char('w'), crossterm::event::KeyModifiers::CONTROL);
        assert_eq!(s.handle_global_key(split_v), Some(Action::SplitVertical));
        assert_eq!(s.handle_global_key(split_h), Some(Action::SplitHorizontal));
        assert_eq!(s.handle_global_key(join), Some(Action::JoinPanes));
        // Global Ctrl+T pop-out and Shift+N add-menu must likewise be returned
        // for dispatch from any window.
        let popout = KeyEvent::new(crossterm::event::KeyCode::Char('t'), crossterm::event::KeyModifiers::CONTROL);
        let add = KeyEvent::new(crossterm::event::KeyCode::Char('N'), crossterm::event::KeyModifiers::SHIFT);
        assert_eq!(s.handle_global_key(popout), Some(Action::PopOut(String::new())));
        assert_eq!(s.handle_global_key(add), Some(Action::OpenAddMenu));
    }

    #[test]
    fn crash_ladder_escalates_and_resets() {
        let t0 = 1_000_000_000i64;

        // First crash → prebuilt restart, consecutive = 1.
        let mut st = ModuleCrashState::default();
        let (rebuild, consecutive) = st.record_crash(t0);
        assert!(!rebuild);
        assert_eq!(consecutive, 1);

        // Second crash within the window → escalate to a rebuild.
        let (rebuild, consecutive) = st.record_crash(t0 + 60_000);
        assert!(rebuild);
        assert_eq!(consecutive, 2);

        // Third crash within the window → still rebuilding, prompt threshold met.
        let (rebuild, consecutive) = st.record_crash(t0 + 120_000);
        assert!(rebuild);
        assert_eq!(consecutive, 3);
        assert!(consecutive >= CONSECUTIVE_CRASH_PROMPT);

        // The module survived a full window → a fresh crash goes back to
        // prebuilt-first. (Last crash was t0+120s; need now ≥ last+30min.)
        let (rebuild, consecutive) = st.record_crash(t0 + 33 * 60 * 1000);
        assert!(!rebuild);
        assert_eq!(consecutive, 1);
    }

    #[test]
    fn the_prompt_flash_is_one_second_at_100ms_ticks() {
        assert_eq!(AppState::PROMPT_FLASH_TICKS, 5);
        // 500ms on + 500ms off at the draw loop's 100ms tick.
        assert_eq!(AppState::PROMPT_FLASH_TICKS * 100 * 2, 1000);
        for tick in 0..AppState::PROMPT_FLASH_TICKS {
            assert!(AppState::prompt_flash_on(tick), "tick {tick} should be lit");
        }
        for tick in AppState::PROMPT_FLASH_TICKS..2 * AppState::PROMPT_FLASH_TICKS {
            assert!(!AppState::prompt_flash_on(tick), "tick {tick} should be dark");
        }
        let mut seen = [false; 2];
        for tick in 0..10 * AppState::PROMPT_FLASH_TICKS {
            seen[AppState::prompt_flash_on(tick) as usize] = true;
        }
        assert!(seen[0] && seen[1], "both phases must be reachable");
    }

    #[test]
    fn crash_backoff_is_exponential_and_capped() {
        assert_eq!(crash_backoff(0), Duration::from_secs(1));
        assert_eq!(crash_backoff(1), Duration::from_secs(1));
        assert_eq!(crash_backoff(2), Duration::from_secs(2));
        assert_eq!(crash_backoff(3), Duration::from_secs(4));
        assert_eq!(crash_backoff(4), Duration::from_secs(8));
        assert_eq!(crash_backoff(10), Duration::from_secs(512));
        // Capped at 10 minutes, never grows further.
        assert_eq!(crash_backoff(11), Duration::from_secs(CRASH_BACKOFF_MAX_SECS as u64));
        assert_eq!(crash_backoff(20), Duration::from_secs(CRASH_BACKOFF_MAX_SECS as u64));
    }

    #[test]
    fn the_pause_flash_alternates_and_both_phases_are_reachable() {
        let t = AppState::PAUSE_FLASH_TICKS;
        assert!(t > 0, "a zero half-cycle would make the phase a division by zero");
        // On at the first tick of a cycle, off at the first tick of the next.
        assert!(AppState::pause_flash_on(0));
        assert!(AppState::pause_flash_on(t - 1));
        assert!(!AppState::pause_flash_on(t));
        assert!(!AppState::pause_flash_on(2 * t - 1));
        assert!(AppState::pause_flash_on(2 * t));

        // A phase must not flicker inside itself (a sub-tick change is a stutter,
        // not a flash), and over a long run both phases must actually occur.
        let mut seen = [false; 2];
        for tick in 0..60 * t {
            let phase = AppState::pause_flash_on(tick);
            seen[phase as usize] = true;
            // Everything within one half-cycle agrees.
            assert_eq!(phase, AppState::pause_flash_on(tick / t * t));
        }
        assert!(seen[0] && seen[1], "only one phase ever occurred: {:?}", seen);
    }

    #[test]
    fn a_global_toggle_binding_is_handed_back_to_the_caller() {
        let mut s = state();
        let key = KeyEvent::new(crossterm::event::KeyCode::Char('t'), crossterm::event::KeyModifiers::CONTROL);
        assert_eq!(s.handle_global_key(key), Some(Action::PopOut(String::new())));
        // Focus moves still resolve to their own Noop, unchanged.
        let tab = KeyEvent::new(crossterm::event::KeyCode::Tab, crossterm::event::KeyModifiers::empty());
        assert_eq!(s.handle_global_key(tab), Some(Action::Noop));
        // An unbound key is still inert.
        let z = KeyEvent::new(crossterm::event::KeyCode::Char('Z'), crossterm::event::KeyModifiers::empty());
        assert_eq!(s.handle_global_key(z), None);
    }

    fn header_area(width: u16) -> Rect {
        Rect { x: 10, y: 3, width, height: 1 }
    }

    fn buttons(width: u16, allow_close: bool) -> Vec<PaneHeaderButton> {
        pane_header_controls(header_area(width), allow_close)
            .into_iter()
            .map(|(button, _)| button)
            .collect()
    }

    #[test]
    fn header_controls_reveal_from_the_right_as_width_permits() {
        assert!(buttons(8, true).is_empty(), "8 cells: no room for a control");
        assert_eq!(buttons(12, true), vec![PaneHeaderButton::Close]);
        assert_eq!(
            buttons(16, true),
            vec![PaneHeaderButton::SplitVertical, PaneHeaderButton::Close]
        );
        assert_eq!(
            buttons(20, true),
            vec![
                PaneHeaderButton::SplitHorizontal,
                PaneHeaderButton::SplitVertical,
                PaneHeaderButton::Close
            ]
        );
        assert_eq!(
            buttons(21, true),
            vec![
                PaneHeaderButton::PopOut,
                PaneHeaderButton::SplitHorizontal,
                PaneHeaderButton::SplitVertical,
                PaneHeaderButton::Close
            ]
        );
        assert_eq!(buttons(24, true), buttons(21, true));
    }

    #[test]
    fn header_controls_are_right_aligned_with_one_cell_gaps() {
        for width in [9u16, 12, 13, 16, 17, 20, 21, 24, 80] {
            let area = header_area(width);
            let controls = pane_header_controls(area, true);
            assert!(!controls.is_empty(), "width {width} must show a control");
            let last = controls.last().unwrap().1;
            assert_eq!(
                last.x + last.width,
                area.x + area.width,
                "width {width}: controls must end at the right edge"
            );
            for pair in controls.windows(2) {
                assert_eq!(
                    pair[0].1.x + pair[0].1.width + 1,
                    pair[1].1.x,
                    "width {width}: exactly one cell between controls"
                );
            }
            // Every button cell hits its own control ...
            for (button, rect) in &controls {
                for x in rect.x..rect.x + rect.width {
                    assert_eq!(
                        pane_header_button_at(area, x, area.y, true),
                        Some(*button),
                        "width {width}: cell {x} is not {button:?}"
                    );
                }
            }
            // ... while the label area, separators and the content row do not.
            assert_eq!(pane_header_button_at(area, area.x, area.y, true), None);
            assert_eq!(pane_header_button_at(area, area.x, area.y + 1, true), None);
            for pair in controls.windows(2) {
                let separator = pair[0].1.x + pair[0].1.width;
                assert_eq!(
                    pane_header_button_at(area, separator, area.y, true),
                    None,
                    "width {width}: separator at {separator} must not be clickable"
                );
            }
        }
    }

    #[test]
    fn disabling_close_drops_the_x_control() {
        assert_eq!(
            buttons(24, false),
            vec![
                PaneHeaderButton::PopOut,
                PaneHeaderButton::SplitHorizontal,
                PaneHeaderButton::SplitVertical
            ]
        );
        // At one-control width `[v]` takes `[x]`'s slot; two slots show
        // `[h] [v]`.
        assert_eq!(buttons(12, false), vec![PaneHeaderButton::SplitVertical]);
        assert_eq!(
            buttons(16, false),
            vec![PaneHeaderButton::SplitHorizontal, PaneHeaderButton::SplitVertical]
        );
    }

    #[test]
    fn header_buttons_map_onto_existing_pane_actions() {
        use crate::bsp::ViewType;
        assert_eq!(
            PaneHeaderButton::PopOut.action(ViewType::Logs),
            Action::PopOut("log".to_string())
        );
        assert_eq!(
            PaneHeaderButton::PopOut.action(ViewType::ModuleManager),
            Action::PopOut("modules".to_string())
        );
        assert_eq!(
            PaneHeaderButton::SplitHorizontal.action(ViewType::Prompts),
            Action::SplitHorizontal
        );
        assert_eq!(
            PaneHeaderButton::SplitVertical.action(ViewType::Prompts),
            Action::SplitVertical
        );
        assert_eq!(
            PaneHeaderButton::Close.action(ViewType::Prompts),
            Action::JoinPanes
        );
    }

    fn leaf_box(id: &str, view: crate::bsp::ViewType) -> Box<crate::bsp::Node> {
        Box::new(crate::bsp::Node::Leaf(crate::bsp::LeafNode {
            id: id.to_string(),
            content: crate::bsp::LeafContent {
                view,
                window: crate::bsp::make_window(view),
            },
            rect: Rect::default(),
        }))
    }

    fn two_leaf_state(axis: crate::bsp::Axis) -> AppState {
        let mut s = state();
        s.tree = crate::bsp::LayoutTree {
            root: Box::new(crate::bsp::Node::Split(crate::bsp::SplitNode {
                axis,
                ratio: 0.5,
                child_a: leaf_box("a", crate::bsp::ViewType::Logs),
                child_b: leaf_box("b", crate::bsp::ViewType::Logs),
                rect: Rect::default(),
            })),
            focus: vec![0],
            dragging: None,
            drag_start: None,
        };
        s
    }

    fn rightmost_button(s: &AppState, leaf_id: &str) -> (PaneHeaderButton, Rect) {
        let rect = s.tree.leaf_rect_by_id(leaf_id).expect("leaf rect");
        let area = Rect { x: rect.x, y: rect.y, width: rect.width, height: 1 };
        *pane_header_controls(area, s.tree.leaf_order().len() > 1)
            .last()
            .expect("a header control")
    }

    #[test]
    fn a_header_button_targets_the_clicked_leaf_not_the_focused_one() {
        let mut s = state();
        s.tree.compute(Rect { x: 0, y: 0, width: 120, height: 40 });
        assert_eq!(s.tree.focused_id(), "info");

        let (button, rect) = rightmost_button(&s, "modules");
        assert_eq!(button, PaneHeaderButton::Close);
        assert_eq!(
            s.pane_header_button_under(rect.x, rect.y),
            Some(("modules".to_string(), PaneHeaderButton::Close)),
            "the clicked pane's id must win over the focused pane's"
        );

        // Focusing the clicked leaf then joining removes exactly that pane.
        s.tree.set_focus_to("modules");
        assert!(s.tree.join_focused());
        assert!(
            s.tree.leaf_order().iter().all(|(id, _)| id != "modules"),
            "the clicked pane must be the one removed"
        );
        assert_eq!(s.tree.leaf_order().len(), 4);
    }

    #[test]
    fn a_header_button_wins_over_a_divider_on_the_same_row() {
        // The lower child of a vertical split has its header on the divider
        // row, so `split_at_point` also reports a hit. Button precedence is
        // intentional: a control cell must never start a drag.
        let mut s = two_leaf_state(crate::bsp::Axis::Vertical);
        s.tree.compute(Rect { x: 0, y: 0, width: 120, height: 40 });
        let (button, rect) = rightmost_button(&s, "b");
        assert_eq!(button, PaneHeaderButton::Close);
        assert!(
            s.tree.split_at_point(rect.x, rect.y).is_some(),
            "this row is also a draggable divider"
        );
        assert_eq!(
            s.pane_header_button_under(rect.x, rect.y),
            Some(("b".to_string(), PaneHeaderButton::Close))
        );
    }

    #[test]
    fn a_single_leaf_header_omits_close() {
        let mut s = state_with_single_leaf(crate::bsp::ViewType::Logs);
        s.tree.compute(Rect { x: 0, y: 0, width: 120, height: 40 });
        let rect = s.tree.leaf_rect_by_id("pane").unwrap();
        let area = Rect { x: rect.x, y: rect.y, width: rect.width, height: 1 };
        assert!(
            pane_header_controls(area, false)
                .iter()
                .all(|(button, _)| *button != PaneHeaderButton::Close)
        );
        // One cell of right padding, then the last control.
        let far_right = rect.x + rect.width - 1;
        assert_eq!(
            s.pane_header_button_under(far_right, rect.y)
                .map(|(_, button)| button),
            None,
            "the header reserves one cell of right padding"
        );
        let hit = s
            .pane_header_button_under(far_right.saturating_sub(1), rect.y)
            .map(|(_, button)| button);
        assert_ne!(hit, Some(PaneHeaderButton::Close));
        assert_eq!(
            hit,
            Some(PaneHeaderButton::SplitVertical),
            "the last control becomes [v] when [x] is omitted"
        );
    }

    #[test]
    fn a_wide_header_renders_every_control() {
        let mut s = state();
        let text = render_state(&mut s, 120, 40);
        assert!(text.contains("[T] [h] [v] [x]"), "{text}");
    }

    #[test]
    fn a_narrow_header_renders_only_the_allowed_subset() {
        // A 12-cell left pane can only fit `[x]`; the wide sibling shows all.
        let mut s = state();
        s.tree = crate::bsp::LayoutTree {
            root: Box::new(crate::bsp::Node::Split(crate::bsp::SplitNode {
                axis: crate::bsp::Axis::Horizontal,
                ratio: 0.1,
                child_a: leaf_box("narrow", crate::bsp::ViewType::Logs),
                child_b: leaf_box("wide", crate::bsp::ViewType::Logs),
                rect: Rect::default(),
            })),
            focus: vec![0],
            dragging: None,
            drag_start: None,
        };
        let text = render_state(&mut s, 120, 40);
        let first_line = text.lines().next().unwrap_or_default();
        let narrow: String = first_line.chars().take(12).collect();
        assert!(narrow.contains("[x]"), "narrow header: {narrow:?}");
        assert!(!narrow.contains("[T]"), "narrow header: {narrow:?}");
        assert!(!narrow.contains("[h]"), "narrow header: {narrow:?}");
        assert!(text.contains("[T] [h] [v] [x]"), "{text}");
    }

    #[test]
    fn a_one_row_tall_pane_renders_without_a_header_or_panic() {
        let mut s = state_with_single_leaf(crate::bsp::ViewType::Logs);
        let _ = render_state(&mut s, 80, 1);
    }

    #[test]
    fn the_help_modal_documents_the_header_controls() {
        let mut s = state();
        s.open_help();
        let text = render_state(&mut s, 100, 40);
        assert!(text.contains("header:"), "{text}");
        assert!(text.contains("[T] popout"), "{text}");
        assert!(text.contains("[x] close"), "{text}");
    }
}

#[cfg(test)]
mod screen_shape_tests {
    use super::*;
    use crate::app::{CredentialSession, ScreenShape};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn state_with_windows() -> AppState {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s
    }

    fn shape(s: &AppState) -> ScreenShape {
        s.screen_shape(120, 40)
    }

    #[test]
    fn a_quiet_frame_keeps_the_same_shape() {
        // Content changes (logs arriving, a message moving) must NOT change the
        // shape, or every frame would trigger a needless full repaint.
        let _g = crate::cores::log::LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = state_with_windows();
        let before = shape(&s);
        for i in 0..50 {
            crate::app::push_log_global(crate::windows::log::LogEntry {
                timestamp: String::new(),
                source: format!("mod-{}", i),
                message: "something happened".to_string(),
                event_type: 1,
            });
        }
        s.stats.total_commands += 50;
        assert_eq!(shape(&s), before, "content churn must not count as a shape change");
    }

    #[test]
    fn every_shape_change_is_detected() {
        let base = {
            let s = state_with_windows();
            shape(&s)
        };

        // Terminal resize.
        let s = state_with_windows();
        assert_ne!(s.screen_shape(121, 40), base, "width change");
        assert_ne!(s.screen_shape(120, 41), base, "height change");

        // Each draggable layout percentage.
        let mut s = state_with_windows();
        s.layout.left_width_pct += 1;
        assert_ne!(shape(&s), base, "left_width_pct");
        let mut s = state_with_windows();
        s.layout.top_height_pct += 1;
        assert_ne!(shape(&s), base, "top_height_pct");
        let mut s = state_with_windows();
        s.layout.log_height_pct += 1;
        assert_ne!(shape(&s), base, "log_height_pct");
        // The new prompts drag.
        let mut s = state_with_windows();
        s.layout.prompts_width_pct += 1;
        assert_ne!(shape(&s), base, "prompts_width_pct");

        // A tree split changes the mounted set.
        let mut s = state_with_windows();
        s.tree.compute(ratatui::layout::Rect { x: 0, y: 0, width: 120, height: 40 });
        assert!(s.tree.split_focused(crate::bsp::Axis::Horizontal));
        assert_ne!(shape(&s), base, "tree split changes window_count");

        // Focus change: moves no geometry, so it must NOT change the shape
        // (else tabbing would force a full clear + repaint every time).
        let mut s = state_with_windows();
        s.active_window = WindowId::Log;
        assert_eq!(shape(&s), base, "focus must not change the shape");

        // A prompt arriving.
        let mut s = state_with_windows();
        s.pending_prompt.push_back(PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(30),
            prompt: cockatiel_client::proto::Prompt::default(),
            text_input: String::new(),
            form_values: Vec::new(),
            form_focus: 0,
        });
        assert_ne!(shape(&s), base, "prompt_count");

        // A credential session opening.
        let mut s = state_with_windows();
        s.credential_session = Some(CredentialSession {
            module_name: "m".to_string(),
            fields: Vec::new(),
            collected: HashMap::new(),
        });
        assert_ne!(shape(&s), base, "credential session");
    }

    #[test]
    fn the_manual_redraw_flag_is_a_latch_until_cleared() {
        let mut s = state_with_windows();
        assert!(!s.force_full_redraw);
        s.force_full_redraw = true;
        // The draw loop consumes it; screen_shape does not, so the flag stays a
        // pure "repaint on the next frame" latch.
        let _ = shape(&s);
        assert!(s.force_full_redraw, "reading the shape must not swallow the request");
    }

    #[test]
    fn a_bottom_pane_dropdown_does_not_render_outside_the_main_area() {
        // `prompts` sits at the bottom-right of the default layout. Opening its
        // dropdown used to place the overlay below the viewport, and
        // `Paragraph::render` wrote past the buffer (a ratatui panic).
        let mut s = state_with_windows();
        s.dropdown.open_for = Some("prompts".to_string());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let main = ratatui::layout::Rect::new(0, 0, 80, 23);
        term.draw(|f| s.render_windows(f, main, false)).unwrap();

        let anchor = s.tree.leaf_rect_by_id("prompts").unwrap();
        let height = crate::bsp::ViewType::all_sorted().len() as u16 + 2;
        let expected_y = (anchor.y + 1).min(main.y + main.height - height);
        assert!(expected_y >= main.y, "the dropdown starts inside the main area");
        assert!(
            expected_y as u32 + height as u32 <= (main.y + main.height) as u32,
            "dropdown ends inside the main area: y={expected_y} h={height} vs {main:?}"
        );
        assert_eq!(
            s.tree.leaf_rect_by_id("prompts"),
            Some(anchor),
            "rendering must not mutate the computed layout"
        );
    }
}

#[cfg(test)]
mod full_repaint_tests {
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Paragraph, Widget};
    use ratatui::Terminal;

    fn paint(area: Rect, buf: &mut ratatui::buffer::Buffer, text: &str, color: Color) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        Paragraph::new(Line::from(Span::styled(
            text.to_string(),
            Style::default().fg(color),
        )))
        .render(area, buf);
    }

    /// ratatui's diff is already correct for cells that go blank, so the value
    /// of clearing on a shape change is INDEPENDENCE from the previous frame:
    /// whatever was on screen before cannot influence the new one. This is the
    /// property the draw loop relies on, and the safety net for any renderer
    /// edge case (a resize mid-frame, a window that stops being drawn).
    #[test]
    fn a_cleared_frame_does_not_depend_on_what_was_there_before() {
        let (w, h) = (40u16, 6u16);
        let new_frame = |f: &mut ratatui::Frame| {
            paint(Rect::new(0, 0, 10, h), f.buffer_mut(), "LOG", Color::Red);
        };

        // Frame 1 covers the whole width with modules text.
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            paint(Rect::new(0, 0, w, h), f.buffer_mut(), "MODULES", Color::Green);
        })
        .unwrap();
        assert_eq!(term.backend().buffer()[(0, 0)].symbol(), "M");

        // Same new frame, diffed (no clear): the backend still shows the old
        // frame's leftovers to the right of the new content.
        term.draw(new_frame).unwrap();
        let diffed = term.backend().buffer().clone();
        assert_eq!(
            diffed[(30, 0)].symbol(),
            " ",
            "a blank cell is correctly cleared by the diff"
        );

        // With the clear the loop performs, the result is byte-identical to a
        // first-ever render of the same frame.
        let mut cleared = Terminal::new(TestBackend::new(w, h)).unwrap();
        cleared.draw(|f| {
            paint(Rect::new(0, 0, w, h), f.buffer_mut(), "MODULES", Color::Green);
        })
        .unwrap();
        let _ = cleared.clear();
        cleared.draw(new_frame).unwrap();
        let cleared_buf = cleared.backend().buffer().clone();

        let mut fresh = Terminal::new(TestBackend::new(w, h)).unwrap();
        fresh.draw(new_frame).unwrap();
        assert_eq!(
            cleared_buf,
            fresh.backend().buffer().clone(),
            "a cleared frame must be identical to a first-ever render"
        );
    }

    #[test]
    fn the_draw_loop_clears_exactly_when_the_shape_changes_or_ctrl_l_asks() {
        use super::AppState;
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );

        // First frame ever: nothing drawn before, so repaint in full.
        let shape = s.screen_shape(100, 30);
        assert!(s.needs_full_repaint(shape, None), "the first frame must repaint");

        // Steady frames: no clear.
        for _ in 0..5 {
            assert!(!s.needs_full_repaint(shape, Some(shape)), "a quiet frame must not clear");
        }

        // Every shape change forces a repaint.
        s.layout.prompts_width_pct += 5;
        let moved = s.screen_shape(100, 30);
        assert!(s.needs_full_repaint(moved, Some(shape)), "a layout drag must repaint");
        // A focus change moves no geometry — it only flips the active-border
        // color, which ratatui's diff already repaints. It must NOT trigger a
        // full clear, or tabbing between panes flashes the whole screen.
        s.active_window = crate::app::WindowId::Log;
        let focused = s.screen_shape(100, 30);
        assert!(!s.needs_full_repaint(focused, Some(moved)), "a focus change must not repaint");

        // Ctrl+L forces a repaint even with nothing changed.
        s.force_full_redraw = true;
        assert!(
            s.needs_full_repaint(focused, Some(focused)),
            "Ctrl+L must repaint on demand"
        );
    }
}

#[cfg(test)]
mod same_view_panes_tests {
    use super::*;
    use crate::bsp::{Axis, LayoutTree, LeafContent, LeafNode, Node, SplitNode, ViewType};
    use crate::windows::log::LogEntry;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use ratatui::Terminal;

    fn log_leaf(id: &str) -> Node {
        Node::Leaf(LeafNode {
            id: id.to_string(),
            content: LeafContent {
                view: ViewType::Logs,
                window: crate::bsp::make_window(ViewType::Logs),
            },
            rect: Rect::default(),
        })
    }

    /// A tree with TWO log panes side by side; focus is on the SECOND.
    fn two_log_panes() -> LayoutTree {
        LayoutTree {
            root: Box::new(Node::Split(SplitNode {
                axis: Axis::Horizontal,
                ratio: 0.5,
                rect: Rect::default(),
                child_a: Box::new(log_leaf("first")),
                child_b: Box::new(log_leaf("second")),
            })),
            focus: vec![1],
            dragging: None,
            drag_start: None,
        }
    }

    fn state_with_two_log_panes() -> AppState {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.tree = two_log_panes();
        s.active_window = WindowId::Log;
        s
    }

    fn rects(s: &AppState, _area: Rect) -> std::collections::HashMap<String, Rect> {
        s.tree
            .leaves()
            .into_iter()
            .map(|(id, _, r, _)| (id, r))
            .collect()
    }

    /// The active filter tab is the only cell run painted with a white
    /// background; find it inside `area` and return its label.
    fn active_filter(buf: &Buffer, area: Rect) -> String {
        for y in area.y..area.y + area.height {
            let mut run = String::new();
            for x in area.x..area.x + area.width {
                let cell = &buf[(x, y)];
                if cell.bg == Color::White {
                    run.push_str(cell.symbol());
                } else if !run.is_empty() {
                    return run.trim().to_string();
                }
            }
            if !run.is_empty() {
                return run.trim().to_string();
            }
        }
        String::new()
    }

    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in buf.area.y..buf.area.y + buf.area.height {
            for x in buf.area.x..buf.area.x + buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// The reported bug: with two panes of the same view, the FOCUSED pane must
    /// receive the key and mutate ITS own state, not the first-mounted pane.
    #[test]
    fn a_key_mutates_the_focused_pane_not_the_first() {
        let _g = crate::cores::log::LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::app::clear_log_global();
        for i in 0..80 {
            crate::app::push_log_global(LogEntry {
                timestamp: String::new(),
                source: "test".to_string(),
                message: format!("scroll-line-{i}"),
                event_type: 1,
            });
        }
        let mut s = state_with_two_log_panes();

        let focused = s.tree.focused_window_ref().unwrap() as *const dyn Window;
        let resolved = s.window_by_id(WindowId::Log).unwrap() as *const dyn Window;
        assert!(std::ptr::eq(focused, resolved), "window_by_id must resolve the focused pane");
        let first = s.tree.window_by_id(WindowId::Log).unwrap() as *const dyn Window;
        assert!(!std::ptr::eq(focused, first), "the focused pane must not be the first leaf");

        // A key handled through the app lands on the focused pane only.
        let mut stats = std::mem::take(&mut s.stats);
        s.get_window_mut(WindowId::Log).unwrap().handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('s'),
                crossterm::event::KeyModifiers::empty(),
            ),
            &mut stats,
        );
        s.stats = stats;

        let area = Rect::new(0, 0, 120, 40);
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| s.render_windows(f, area, false)).unwrap();
        let buf = term.backend().buffer().clone();
        let rects = rects(&s, area);
        let pane_text = |r: Rect| -> String {
            let mut out = String::new();
            for y in r.y..r.y + r.height {
                for x in r.x..r.x + r.width {
                    out.push_str(buf[(x, y)].symbol());
                }
                out.push('\n');
            }
            out
        };
        assert_ne!(
            pane_text(rects["first"]),
            pane_text(rects["second"]),
            "the focused pane must scroll independently of the first"
        );
    }

    /// One global push is rendered by BOTH log panes (they share the buffer),
    /// while each keeps its own filter/scroll.
    #[test]
    fn one_global_push_is_rendered_by_both_log_panes() {
        // The buffer is process-global; serialize with the other log-core tests
        // so a parallel push flood cannot evict our line (cap 500).
        let _g = crate::cores::log::LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::app::clear_log_global();
        let message = "shared-buffer-line-7f3a";
        crate::app::push_log_global(LogEntry {
            timestamp: String::new(),
            source: "test".to_string(),
            message: message.to_string(),
            event_type: 1,
        });

        let mut s = state_with_two_log_panes();
        let area = Rect::new(0, 0, 120, 560);
        let mut term = Terminal::new(TestBackend::new(120, 560)).unwrap();
        term.draw(|f| s.render_windows(f, area, false)).unwrap();
        let text = buffer_text(term.backend().buffer());

        assert_eq!(
            text.matches(message).count(),
            2,
            "each of the two panes must render the shared line:\n{text}"
        );
    }
}

#[cfg(test)]
mod shared_snapshot_tests {
    use super::*;
    use crate::db::ModuleStatus;
    use crate::windows::log::LogEntry;

    fn entry(source: &str, message: &str) -> LogEntry {
        LogEntry {
            timestamp: String::new(),
            source: source.into(),
            message: message.into(),
            event_type: 1,
        }
    }

    fn module(name: &str, status: &str) -> ModuleStatus {
        ModuleStatus {
            name: name.into(),
            description: String::new(),
            status: status.into(),
            position: String::new(),
            credentials: Vec::new(),
            credential_values: Default::default(),
            config_complete: false,
            alive: true,
            avg_ms: None,
            ping_ms: None,
            ram_bytes: None,
            autostart: false,
            profiles: Vec::new(),
            profile_styles: Default::default(),
            active_profile: "auto".to_string(),
            in_active_profile: false,
            is_adapter: false,
            profile_locked: false,
            is_control: false,
            live_only: false,
            building: false,
            build_percent: None,
            version: String::new(),
            git_commit: String::new(),
            setup_url: String::new(),
            authority: 0,
            price: 0,
            min_rank: 0.0,
            color: String::new(),
            derived_from: None,
            is_remote: false,
        }
    }

    /// The snapshot crosses the wire as JSON, so it has to survive a round trip.
    #[test]
    fn snapshot_round_trips_through_json() {
        let snap = SharedSnapshot {
            logs: vec![entry("a", "b")],
            module_status: vec![("mod".into(), "starting".into())],
            connected: true,
            engine_status: "connected".into(),
        };
        let json = serde_json::to_string(&snap).unwrap();
        let back: SharedSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back.logs.len(), 1);
        assert_eq!(back.logs[0].source, "a");
        assert_eq!(
            back.module_status,
            vec![("mod".to_string(), "starting".to_string())]
        );
        assert!(back.connected);
        assert_eq!(back.engine_status, "connected");
    }

    /// A detached window REPLACES its log buffer with the parent's; a live log
    /// line still appends.
    #[test]
    fn set_log_global_replaces_the_buffer() {
        let _g = crate::cores::log::LOG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_log_global(vec![entry("x", "1")]);
        assert_eq!(log_snapshot().len(), 1);
        push_log_global(entry("y", "2"));
        assert_eq!(log_snapshot().len(), 2);
        set_log_global(vec![entry("z", "3")]);
        let s = log_snapshot();
        assert_eq!(s.len(), 1, "set replaces, not appends");
        assert_eq!(s[0].source, "z");
    }

    /// The parent's per-module statuses overlay the child's engine-reported list
    /// by NAME, leaving other entries untouched.
    #[test]
    fn apply_module_ram_prefers_the_engine_value_and_falls_back_to_the_local_sample() {
        let mut state = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let mut self_reported = module("self", "connected");
        self_reported.ram_bytes = Some(900);
        state.stats.module_entries = vec![
            self_reported,
            module("local", "connected"),
            module("remote", "connected"),
        ];
        state.stats.engine_ram_bytes = Some(1);
        state.module_ram.lock().unwrap().extend([
            ("self".to_string(), 111),
            ("local".to_string(), 222),
            ("engine".to_string(), 333),
        ]);

        apply_module_ram(&mut state);

        assert_eq!(state.stats.module_entries[0].ram_bytes, Some(900), "self-report wins");
        assert_eq!(state.stats.module_entries[1].ram_bytes, Some(222), "local fallback fills a gap");
        assert_eq!(state.stats.module_entries[2].ram_bytes, None, "an unmanaged module is never guessed");
        assert_eq!(state.stats.engine_ram_bytes, Some(333));
    }

    #[test]
    fn apply_module_status_overlays_by_name() {
        let mut entries = vec![module("a", "connected"), module("b", "connected")];
        apply_module_status(
            &mut entries,
            &[
                ("b".to_string(), "starting".to_string()),
                ("missing".to_string(), "crashed".to_string()),
            ],
        );
        assert_eq!(entries[0].status, "connected");
        assert_eq!(entries[1].status, "starting");
    }
}

#[cfg(test)]
mod overlay_geometry_tests {
    use super::*;

    fn inside(viewport: Rect, rect: Rect) -> bool {
        rect.width > 0
            && rect.height > 0
            && rect.x >= viewport.x
            && rect.y >= viewport.y
            && rect.x as u32 + rect.width as u32 <= viewport.x as u32 + viewport.width as u32
            && rect.y as u32 + rect.height as u32 <= viewport.y as u32 + viewport.height as u32
    }

    fn state() -> AppState {
        AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        )
    }

    #[test]
    fn a_bottom_pane_dropdown_fits_a_tiny_viewport() {
        for (w, h) in [(80u16, 10u16), (20, 10)] {
            let mut s = state();
            s.dropdown.open_for = Some("prompts".to_string());
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h + 1)).unwrap();
            let main = Rect::new(0, 0, w, h);
            term.draw(|f| s.render_windows(f, main, false))
                .unwrap_or_else(|e| panic!("draw at {w}x{h} must not panic: {e}"));
        }
    }

    #[test]
    fn the_help_modal_fits_a_tiny_viewport() {
        let mut s = state();
        s.help_open = true;
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 8)).unwrap();
        let main = Rect::new(0, 0, 80, 7);
        term.draw(|f| s.render_windows(f, main, false)).unwrap();
    }

    #[test]
    fn anchored_overlay_rect_is_always_inside_the_viewport() {
        let anchors = [(0u16, 0u16), (0, 1), (0, 7), (5, 5), (50, 50), (u16::MAX, u16::MAX)];
        let overlays = [(1u16, 1u16), (37, 11), (500, 500)];
        for vw in 1u16..=200 {
            for vh in 1u16..=200 {
                let viewport = Rect::new(0, 0, vw, vh);
                for (ax, ay) in anchors {
                    let anchor = Rect::new(ax, ay, 1, 1);
                    for (w, h) in overlays {
                        let rect = anchored_overlay_rect(viewport, anchor, w, h).unwrap();
                        assert!(
                            inside(viewport, rect),
                            "dropdown {rect:?} escaped viewport {viewport:?} (anchor {anchor:?}, {w}x{h})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn centered_overlay_rect_is_always_inside_the_viewport() {
        let overlays = [(1u16, 1u16), (60, 10), (500, 500)];
        for vw in 1u16..=200 {
            for vh in 1u16..=200 {
                let viewport = Rect::new(0, 0, vw, vh);
                for (w, h) in overlays {
                    let rect = centered_overlay_rect(viewport, w, h).unwrap();
                    assert!(inside(viewport, rect), "help modal {rect:?} escaped viewport {viewport:?}");
                }
            }
        }
    }

    #[test]
    fn zero_area_overlays_and_viewports_are_skipped() {
        let viewport = Rect::new(0, 0, 80, 24);
        assert_eq!(anchored_overlay_rect(viewport, viewport, 10, 10), Some(Rect::new(0, 1, 10, 10)));
        assert_eq!(anchored_overlay_rect(Rect::new(0, 0, 0, 24), viewport, 10, 10), None);
        assert_eq!(anchored_overlay_rect(Rect::new(0, 0, 80, 0), viewport, 10, 10), None);
        assert_eq!(anchored_overlay_rect(viewport, viewport, 0, 10), None);
        assert_eq!(anchored_overlay_rect(viewport, viewport, 10, 0), None);
        assert_eq!(centered_overlay_rect(Rect::new(0, 0, 0, 0), 10, 10), None);
        assert_eq!(centered_overlay_rect(viewport, 0, 10), None);
        assert_eq!(centered_overlay_rect(viewport, 10, 0), None);
    }
}
