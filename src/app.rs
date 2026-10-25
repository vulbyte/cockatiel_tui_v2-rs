use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Global queue of supervisor messages (start/stop/build/crash events) that the
/// main loop drains into the log window. Kept out of the terminal so starting
/// modules never scribbles clear text over the ratatui screen.
pub static SUPERVISOR_LOGS: OnceLock<Arc<Mutex<VecDeque<crate::windows::log::LogEntry>>>> =
    OnceLock::new();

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

use crossterm::event::{KeyEvent, MouseEvent};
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
    Prompts,
    /// Detached pop-out user database view. NOT part of the embedded window
    /// cycle (`all()`), so it never joins the focus rotation.
    Users,
    /// Stream manager: schedule/update a stream's title, start time and
    /// thumbnail. Writes `stream_control`; the adapters poll `stream_schedule`.
    StreamManager,
    /// Detached user-management view: fuzzy search + per-user action menu
    /// (reprimand / commendation / score adjust / link account). Like `Users`,
    /// NOT part of the embedded window cycle.
    UserManagement,
    /// Audit view: held-for-review messages, approved or rejected in place. The
    /// data is TUI-only (the engine gates `audit_list`/`audit_approve`/
    /// `audit_reject` to the control surface).
    Audit,
}

impl WindowId {
    pub fn name(&self) -> &'static str {
        match self {
            WindowId::Logo => "logo",
            WindowId::Log => "log",
            WindowId::Modules => "modules",
            WindowId::Chart => "chart",
            WindowId::Prompts => "prompts",
            WindowId::Users => "users",
            WindowId::StreamManager => "stream_manager",
            WindowId::UserManagement => "user_management",
            WindowId::Audit => "audit",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            WindowId::Logo => "cockatiel",
            WindowId::Log => "log",
            WindowId::Modules => "modules",
            WindowId::Chart => "message chart",
            WindowId::Prompts => "prompts",
            WindowId::Users => "user database",
            WindowId::StreamManager => "stream manager",
            WindowId::UserManagement => "user management",
            WindowId::Audit => "audit",
        }
    }
}

/// An unanswered prompt from the engine (or another module), shown as a dialog.
pub struct PendingPrompt {
    pub prompt: Prompt,
    pub deadline: Instant,
    /// Typed text for free-text prompts (`prompt.input_label` is non-empty).
    pub text_input: String,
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
    /// The config the editor key should open, when THIS window can answer for
    /// its own selection. `None` means "the caller decides" — which is what a
    /// module row wants, because plugin directories live with the supervisor
    /// and not in the window. The engine row answers here, because no plugin
    /// list contains the engine.
    fn config_editor_target(&self, _stats: &GlobalStats) -> Option<(ConfigTarget, String, std::path::PathBuf)> { None }
    /// True when the window's config editor is active (it consumes all keys).
    fn in_editor(&self) -> bool { false }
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
    /// Open the autostart confirmation dialog for `module`, targeting the
    /// opposite of its current (`current`) state. Only the modules window
    /// implements it.
    fn open_autostart_dialog(&mut self, _module: String, _current: bool) {}
    /// Open the cost (points) editor for `module`, prefilled with `current`.
    fn open_price_dialog(&mut self, _module: String, _current: String) {}
    /// Open the minimum-rank (0-1) editor for `module`, prefilled with `current`.
    fn open_rank_dialog(&mut self, _module: String, _current: String) {}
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
    pub active: WindowId,
    pub editing: bool,
    pub prompting: bool,
    pub prompt_count: usize,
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
        let idx = crate::bsp::ViewType::all_sorted().iter().position(|v| *v == current).unwrap_or(0);
        self.open_for = Some(leaf_id.to_string());
        self.cursor = idx;
    }

    pub fn close(&mut self) {
        self.open_for = None;
    }

    pub fn is_open(&self) -> bool {
        self.open_for.is_some()
    }

    /// Move the cursor up one, wrapping.
    pub fn cursor_up(&mut self) {
        let n = crate::bsp::ViewType::all_sorted().len();
        self.cursor = if self.cursor == 0 { n - 1 } else { self.cursor - 1 };
    }

    /// Move the cursor down one, wrapping.
    pub fn cursor_down(&mut self) {
        let n = crate::bsp::ViewType::all_sorted().len();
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

impl AppState {
    pub fn new(colors: ColorConfig, hotkeys: HotkeyConfig) -> Self {
        let tree = crate::bsp::default_tree();
        Self {
            active_window: tree.focused_view().window_id(),
            tree,
            dropdown: DropdownState::default(),
            layout_path: None,
            help_open: false,
            tts_enabled: false,
            tts: Box::new(crate::tts::MutedBackend),
            terminal_emulator: None,
            audit_limit: crate::db::DEFAULT_AUDIT_LIMIT,
            force_full_redraw: false,
            stats: GlobalStats::default(),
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
            rebuild_tx: None,
            rebuild_attempts: Arc::new(Mutex::new(HashMap::new())),
            restart_tx: None,
            retry_tx: None,
            crash_state: Arc::new(Mutex::new(HashMap::new())),
            launch_tx: None,
            pending_prompt: VecDeque::new(),
            selected_prompt: 0,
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
            active: self.active_window,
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

    pub fn handle_global_key(&mut self, key: KeyEvent) -> Option<Action> {
        if let Some(action) = self.hotkeys.global.get(&key) {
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
                // Pane management: split/join work from any focused pane, so
                // they are forwarded for dispatch like the pause toggle.
                Action::SplitVertical => return Some(Action::SplitVertical),
                Action::SplitHorizontal => return Some(Action::SplitHorizontal),
                Action::JoinPanes => return Some(Action::JoinPanes),
                // Shift+T (window toggle): open the view-type dropdown for
                // the focused pane, from any window.
                Action::WindowToggle => return Some(Action::WindowToggle),
                _ => {}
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
        }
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
            Line::from(Span::styled("  split-v: split this view vertically", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  split-h: split this view horizontally", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  join:    close this pane into its sibling", Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("  Ctrl+T:  change this pane's view", Style::default().fg(Color::Cyan))),
        ];
        let w = text.iter().map(|l| l.width()).max().unwrap_or(30) as u16 + 4;
        let h = text.len() as u16 + 2;
        let Some(area) = centered_overlay_rect(size, w, h) else { return };
        let block = Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::Yellow));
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
        let text = Line::from(vec![
            Span::styled(" [v] ", Style::default().fg(Color::Black).bg(bg).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {} ", view.name()), Style::default().fg(Color::Black).bg(bg)),
        ]);
        Paragraph::new(text).render(area, frame.buffer_mut());
    }

    /// Render the open view-type dropdown, positioned 1 line below the focused
    /// leaf's header, shifted left if it would go off-screen.
    fn render_dropdown(&self, frame: &mut ratatui::Frame, size: ratatui::layout::Rect) {
        let Some(leaf_id) = &self.dropdown.open_for else { return };
        let Some(rect) = self.tree.leaf_rect_by_id(leaf_id) else { return };
        let items = crate::bsp::ViewType::all_sorted();

        // The dropdown sits one line below the header, at the leaf's left edge.
        // Compute its width from the longest view name (with padding).
        let list_h = items.len() as u16 + 2; // items + select/exit footer (2 rows)
        let mut width = 12u16;
        for v in &items {
            width = width.max(v.name().len() as u16 + 4);
        }
        // Plus the footer's width.
        width = width.max("select:  <confirm> ".len() as u16 + 4);

        // Keep the whole overlay inside the viewport: a pane low in the layout
        // would otherwise place it below the buffer and `Paragraph::render`
        // would write past the end (a ratatui panic).
        let Some(area) = anchored_overlay_rect(size, rect, width, list_h) else { return };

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
        let key = KeyEvent::new(crossterm::event::KeyCode::Char('p'), crossterm::event::KeyModifiers::empty());
        assert_eq!(s.handle_global_key(key), Some(Action::TogglePipelinePause));
        // Focus moves still resolve to their own Noop, unchanged.
        let tab = KeyEvent::new(crossterm::event::KeyCode::Tab, crossterm::event::KeyModifiers::empty());
        assert_eq!(s.handle_global_key(tab), Some(Action::Noop));
        // An unbound key is still inert.
        let z = KeyEvent::new(crossterm::event::KeyCode::Char('Z'), crossterm::event::KeyModifiers::empty());
        assert_eq!(s.handle_global_key(z), None);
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

        // Focus change.
        let mut s = state_with_windows();
        s.active_window = WindowId::Log;
        assert_ne!(shape(&s), base, "active window");

        // A prompt arriving.
        let mut s = state_with_windows();
        s.pending_prompt.push_back(PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(30),
            prompt: cockatiel_client::proto::Prompt::default(),
            text_input: String::new(),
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
        s.active_window = crate::app::WindowId::Log;
        let focused = s.screen_shape(100, 30);
        assert!(s.needs_full_repaint(focused, Some(moved)), "a focus change must repaint");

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
        let mut s = state_with_two_log_panes();

        // The accessor resolves the focused (second) pane...
        let focused = s.tree.focused_window_ref().unwrap() as *const dyn Window;
        let resolved = s.window_by_id(WindowId::Log).unwrap() as *const dyn Window;
        assert!(
            std::ptr::eq(focused, resolved),
            "window_by_id must resolve the focused pane"
        );
        // ...and NOT the first leaf (which is a different pane).
        let first = s.tree.window_by_id(WindowId::Log).unwrap() as *const dyn Window;
        assert!(
            !std::ptr::eq(focused, first),
            "the focused pane must not be the first leaf"
        );

        // A key handled through the app lands on the focused pane only.
        let mut stats = std::mem::take(&mut s.stats);
        s.get_window_mut(WindowId::Log).unwrap().handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('3'),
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

        assert_eq!(
            active_filter(&buf, rects["second"]),
            "[Errors]",
            "the focused pane's filter changed"
        );
        assert_eq!(
            active_filter(&buf, rects["first"]),
            "[All]",
            "the first pane must be untouched"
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
            autostart: false,
            version: String::new(),
            git_commit: String::new(),
            authority: 0,
            price: 0,
            min_rank: 0.0,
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
