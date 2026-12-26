use std::collections::HashMap;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

use crate::windows::modules::StageDirection;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Action {
    FocusLeft,
    FocusDown,
    FocusUp,
    FocusRight,
    FocusNext,
    FocusPrev,
    Quit,
    ToggleModule,
    DisconnectModule,
    StartModule(String),
    StopModule(String),
    DeleteModule(String),
    /// The `S` key: open the autostart CONFIRMATION dialog for the selected
    /// module (the dialog resolves to [`Action::SetAutostart`]).
    ToggleAutostart(String),
    /// Write the module's autostart flag to `value`. Produced by the autostart
    /// confirmation dialog — never bound to a key directly.
    SetAutostart(String, bool),
    /// The `Shift+L` key: open the live-only CONFIRMATION dialog for the
    /// selected module (the dialog resolves to [`Action::SetLiveOnly`]).
    ToggleLiveOnly(String),
    /// Write the module's live-only flag to `value`. Produced by the live-only
    /// confirmation dialog — never bound to a key directly.
    SetLiveOnly(String, bool),
    /// Column manipulation (active at any scroll position once a column is
    /// selected). These carry no payload — the modules window owns the column
    /// state — and are never dispatchable: the window's `handle_key` does the
    /// work, these variants only surface the bindings in the hotkey config and
    /// the hint bar.
    ColumnSelectLeft,
    ColumnSelectRight,
    ColumnResizeLeft,
    ColumnResizeRight,
    ColumnCollapse,
    /// The `C` key: open the cost (points) editor for the selected module.
    EditModulePrice(String),
    /// The `R` key: open the minimum-rank (0-1) editor for the selected module.
    EditModuleRank(String),
    /// The `G` key: open the permissions popup for the selected module. Resolves
    /// to [`Action::SetModuleAuthority`] on Enter.
    EditModuleAuthority(String),
    /// Write the module's authority tier (numeric value) to its manifest.
    /// Produced by the permissions popup — never bound to a key directly.
    SetModuleAuthority(String, u32),
    /// Write the module's price to `value` (parsed). Produced by the cost
    /// editor dialog — never bound to a key directly.
    SetModulePrice(String, String),
    /// Write the module's minimum rank (0-1) to `value` (parsed). Produced by
    /// the rank editor dialog — never bound to a key directly.
    SetModuleRank(String, String),
    /// Duplicate the selected module under a NEW module name (the engine gives
    /// it a fresh instance UUID) and launch it as its own process — a second,
    /// independent instance sharing the original's binary + config.
    DuplicateModule(String),
    AddNote,
    ShowInfo,
    SelectModule,
    TimeWindow5m,
    TimeWindow1h,
    TimeWindow6h,
    TimeWindow24h,
    /// The `5` key: enter the chart's custom time-window input mode. Not
    /// dispatchable — it only carries a hint-bar label, and the chart window's
    /// own `handle_key` does the actual work (it needs the live `GlobalStats`).
    TimeWindowCustom,
    ZoomIn,
    ZoomOut,
    TogglePlatform,
    PopOut(String),
    EditCredentials(String),
    EditConfig(String),
    /// Open the user database's own config.json editor (its rank decay, score
    /// divisor, etc.). The user-db is self-contained and reads only this file.
    EditUserDbConfig,
    /// Open the TUI's own config.json editor (`launch_engine`, `auto_start`,
    /// `terminal_emulator`, ...). Missing keys are backfilled before editing.
    EditTuiConfig,
    /// Confirm then empty a module's `.env` + `config.json` values (keys kept).
    ClearModuleConfig(String),
    RunTests,
    /// One-shot user-database query from the detached users window
    /// (`query_id`, JSON payload in `sql`), sent via `WsCommand::SendQuery`.
    UserQuery(String, String),
    /// Pause / resume the engine's dispatch gate. Global (engine-wide, not
    /// module-scoped), so it is bound in the `nav` section and dispatched with
    /// the negation of the currently-known state.
    TogglePipelinePause,
    /// Toggle the engine's manual stream-liveness override (start/stop the
    /// `live_only` modules without an actual stream). Dispatched with the
    /// negation of the currently-known live state.
    ToggleStreamLive,
    /// Forget the engine: ask it to shut down (it decides whether to obey), then
    /// drop the connection and everything the TUI learned from it.
    ///
    /// Engine-row only, and TUI-side only — "remove" means the TUI forgets the
    /// engine, NOT that the operator's `config.json` / `.env` are destroyed. The
    /// verb is deliberately not `Delete`, because that is what the neighbouring
    /// `DeleteModule` does.
    RemoveEngine,
    /// Kill the supervised engine child and launch it again — the action the
    /// config editor's "restart the engine to apply" warning points at. Refused
    /// when the TUI is not the engine's parent, and when the engine has been
    /// removed from the TUI.
    RestartEngine,
    /// Move a module through the pipeline by a Shift+arrow DIRECTION
    /// (`preprocess` < `inprocess` < `postprocess`), rewriting its position in
    /// the engine's `config.json` ordering. Produced by Shift+up/down in the
    /// modules window; the payload is `(module name, direction)`. The window
    /// has no access to the engine's chain order, so it sends only the
    /// direction and the dispatcher — which owns the supervisor — resolves what
    /// the move actually is (a stage jump, or an in-process reorder).
    MoveModuleStage(String, StageDirection),
    /// Split the focused pane vertically (top/bottom).
    SplitVertical,
    /// Split the focused pane horizontally (left/right).
    SplitHorizontal,
    /// Join the focused pane into its sibling.
    JoinPanes,
    /// Open the users panel as a sub-window: focus an existing `top_users`
    /// pane if one is mounted, otherwise do nothing (the user creates a pane
    /// themselves via split + the view dropdown). Never auto-splits and never
    /// pops out a separate window.
    OpenUsers,
    /// Open the per-pane view-type dropdown (the `[v] view_type` header menu)
    /// for the focused pane. Bound to Shift+T by default (the "window toggle"
    /// — switch what window a pane shows). Same action as clicking the `[v]`
    /// header or pressing Ctrl+T.
    WindowToggle,
    /// Open the add-module folder browser in the modules window (`n`). The
    /// window owns the browser state; the dispatcher only opens it at the
    /// configured modules directory.
    OpenModuleBrowser,
    /// Open the module profiles manager in the modules window (`Shift+P`).
    OpenProfiles,
    /// Create a custom profile with the carried name and style. Produced by
    /// the profiles manager — never bound to a key directly.
    CreateProfile(String, String, String),
    /// Delete the carried custom profile. Produced by the profiles manager.
    DeleteProfile(String),
    /// Rename the carried custom profile to the second name. Produced by the
    /// profiles manager.
    RenameProfile(String, String),
    /// Set the engine's active profile (`auto` or a custom name). Produced by
    /// the profiles manager.
    SetProfileActive(String),
    /// Set a profile's display abbreviation and/or colour. Produced by the
    /// profiles style editor.
    SetProfileStyle(String, String, String),
    /// Replace a profile's module membership. Produced by the membership
    /// editor.
    SetProfileModules(String, Vec<String>),
    /// Toggle the carried module's membership in the carried profile. Produced
    /// by pressing Enter/Space on that profile's column while in column mode.
    ToggleProfileMembership { profile: String, module: String },
    /// Adopt the module whose manifest lives in the carried directory, then
    /// launch it. `AdoptMode` says how a module that lives OUTSIDE the standard
    /// modules directory is brought in (the browser resolves the user's choice
    /// before emitting this).
    AdoptModule(std::path::PathBuf, AdoptMode),
    /// Approve a held-for-audit message (resubmit it as a normal message),
    /// carrying its uuid7. Produced by the audit window; the payload is filled
    /// from the window's selection (see `fill_window_action`).
    AuditApprove(String),
    /// Reject a held-for-audit message (mark it failed), carrying its uuid7.
    AuditReject(String),
    /// Re-fetch the held-for-audit list immediately (`audit_list`), without
    /// waiting for the next poll tick. Produced by the audit window.
    AuditRefresh,
    /// Open the database manager dialog in the modules window (`Shift+M`) and
    /// fetch `db_info`.
    OpenDatabaseManager,
    /// Re-fetch `db_info` for the open database manager.
    DbManagerRefresh,
    /// Preview deleting stats samples older than the carried day count
    /// (`db_cleanup_preview`). Produced by the database manager.
    DbCleanupPreview(u32),
    /// Execute the stats cleanup for the carried day count (`db_cleanup`).
    /// Produced by the database manager after its confirmation step.
    DbCleanup(u32),
    /// Open the Remote Nodes panel in the modules window (`Shift+F`) and fetch
    /// `node_list`.
    OpenRemoteNodes,
    /// Re-fetch `node_list` for the open Remote Nodes panel.
    NodeRefresh,
    /// Ask the engine to connect to a remote node (`node_connect`).
    NodeConnect { host: String, port: u16, name: String },
    /// Add selected discovered modules from a remote node as normal modules
    /// (`node_add_modules`). Produced by the discovered-module checklist.
    NodeAddModules {
        node_id: String,
        system_name: String,
        modules: Vec<String>,
        start: bool,
    },
    /// Approve a pending remote node (`node_approve`).
    NodeApprove(String),
    /// Deny a pending remote node (`node_deny`).
    NodeDeny(String),
    /// Make a remote node listen on an address/port (`node_set_listen`).
    NodeSetListen {
        node_id: String,
        bind_addr: String,
        port: u16,
        enabled: bool,
    },
    Noop,
}

/// How an adopted module folder is placed relative to the standard modules
/// directory. Chosen by the operator in the browser's confirm/relink step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdoptMode {
    /// The folder is already inside the standard modules directory; use it as
    /// is.
    InPlace,
    /// Move the folder into the standard directory, deleting the original so no
    /// stale copy is left behind.
    Move,
    /// Symlink the folder into the standard directory, leaving the original in
    /// place.
    Link,
}

#[derive(Debug, Deserialize)]
struct HotkeyFile {
    /// New schema (the NEW_UI spec): the global bindings.
    #[serde(default)]
    global_context: HashMap<String, String>,
    /// New schema: the window/pane-management bindings (split/join/etc.).
    #[serde(default)]
    window_management: HashMap<String, String>,
    /// Legacy schema (kept for backward compat): the nav section.
    #[serde(default)]
    nav: HashMap<String, String>,
    #[serde(default)]
    modules: HashMap<String, String>,
    #[serde(default)]
    chart: HashMap<String, String>,
    #[serde(default)]
    editor: HashMap<String, String>,
}

/// Config-editor actions (bound via the `editor` section of the key map).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditorAction {
    MoveUp,
    MoveDown,
    CursorLeft,
    CursorRight,
    Commit,
    SaveExit,
}

#[derive(Debug, Clone)]
pub struct HotkeyConfig {
    pub global: HashMap<KeyEvent, Action>,
    #[allow(dead_code)]
    pub window_actions: HashMap<String, HashMap<KeyEvent, Action>>,
    /// Config-editor bindings (j/k/w/s/arrows/Enter/Esc by default).
    pub editor_actions: HashMap<KeyEvent, EditorAction>,
    /// Display shifted letters as `A` (true) or `shift+A` (false). A display
    /// preference only: both spellings always work. Read from the TUI's
    /// `config.json` at startup; defaults to true.
    pub concise_hotkeys: bool,
}

impl HotkeyConfig {
    /// The config-editor action bound to `key`, if any.
    pub fn editor_action(&self, key: &KeyEvent) -> Option<EditorAction> {
        key_variants(key)
            .into_iter()
            .find_map(|k| self.editor_actions.get(&k).copied())
    }

    pub fn global_action(&self, key: &KeyEvent) -> Option<&Action> {
        key_variants(key)
            .into_iter()
            .find_map(|k| self.global.get(&k))
    }

    pub fn window_action(&self, window: &str, key: &KeyEvent) -> Option<&Action> {
        let map = self.window_actions.get(window)?;
        key_variants(key)
            .into_iter()
            .find_map(|k| map.get(&k))
    }
}

/// Terminals differ in how they report shifted letters: legacy protocols send
/// `Char('S')`, some enhanced protocols send `Char('s') + SHIFT`. Normalize
/// those to the canonical uppercase forms (with and without SHIFT).
///
/// Unshifted lowercase NEVER maps to uppercase: lowercase `w`/`a`/`s`/`d` and
/// `h`/`j`/`k`/`l` are navigation, so they must not trigger the Shift+letter
/// module/global actions.
fn key_variants(key: &KeyEvent) -> Vec<KeyEvent> {
    let mut out = vec![*key];
    if let KeyCode::Char(c) = key.code {
        if c.is_alphabetic() {
            let upper = c.to_uppercase().next().unwrap_or(c);
            let lower = c.to_lowercase().next().unwrap_or(c);
            if key.modifiers.contains(KeyModifiers::SHIFT) || c.is_uppercase() {
                out.push(KeyEvent::new(KeyCode::Char(upper), KeyModifiers::empty()));
                out.push(KeyEvent::new(KeyCode::Char(upper), KeyModifiers::SHIFT));
                out.push(KeyEvent::new(KeyCode::Char(lower), KeyModifiers::SHIFT));
            }
        }
    }
    let mut dedup = Vec::with_capacity(out.len());
    for k in out {
        if !dedup.contains(&k) {
            dedup.push(k);
        }
    }
    dedup
}

fn parse_key(s: &str) -> Option<KeyEvent> {
    let parts: Vec<&str> = s.split('+').collect();
    let mut modifiers = KeyModifiers::empty();
    let mut code = None;

    for part in &parts {
        match *part {
            "Ctrl" | "ctrl" => modifiers |= KeyModifiers::CONTROL,
            "Alt" | "alt" => modifiers |= KeyModifiers::ALT,
            "Shift" | "shift" => modifiers |= KeyModifiers::SHIFT,
            "Left" => code = Some(KeyCode::Left),
            "Right" => code = Some(KeyCode::Right),
            "Up" => code = Some(KeyCode::Up),
            "Down" => code = Some(KeyCode::Down),
            "Tab" => code = Some(KeyCode::Tab),
            "BackTab" => {
                // crossterm reports Shift+Tab as BackTab with SHIFT modifier
                modifiers |= KeyModifiers::SHIFT;
                code = Some(KeyCode::BackTab);
            }
            "Enter" => code = Some(KeyCode::Enter),
            "Esc" => code = Some(KeyCode::Esc),
            "Space" => code = Some(KeyCode::Char(' ')),
            "Backspace" => code = Some(KeyCode::Backspace),
            "Delete" => code = Some(KeyCode::Delete),
            "Home" => code = Some(KeyCode::Home),
            "End" => code = Some(KeyCode::End),
            "PageUp" => code = Some(KeyCode::PageUp),
            "PageDown" => code = Some(KeyCode::PageDown),
            c if c.len() == 1 => {
                let ch = c.chars().next()?;
                code = Some(KeyCode::Char(ch));
            }
            _ => return None,
        }
    }

    Some(KeyEvent::new(code?, modifiers))
}

fn parse_action(s: &str) -> Action {
    match s {
        "FocusLeft" => Action::FocusLeft,
        "FocusDown" => Action::FocusDown,
        "FocusUp" => Action::FocusUp,
        "FocusRight" => Action::FocusRight,
        "FocusNext" => Action::FocusNext,
        "FocusPrev" => Action::FocusPrev,
        "Quit" => Action::Quit,
        "ToggleModule" => Action::ToggleModule,
        "DisconnectModule" => Action::DisconnectModule,
        "StartModule" => Action::StartModule(String::new()),
        "StopModule" => Action::StopModule(String::new()),
        "DeleteModule" => Action::DeleteModule(String::new()),
        "ToggleAutostart" => Action::ToggleAutostart(String::new()),
        "ToggleLiveOnly" => Action::ToggleLiveOnly(String::new()),
        "ColumnSelectLeft" => Action::ColumnSelectLeft,
        "ColumnSelectRight" => Action::ColumnSelectRight,
        "ColumnResizeLeft" => Action::ColumnResizeLeft,
        "ColumnResizeRight" => Action::ColumnResizeRight,
        "ColumnCollapse" => Action::ColumnCollapse,
        "EditModulePrice" => Action::EditModulePrice(String::new()),
        "EditModuleRank" => Action::EditModuleRank(String::new()),
        "EditModuleAuthority" => Action::EditModuleAuthority(String::new()),
        "DuplicateModule" => Action::DuplicateModule(String::new()),
        "AddNote" => Action::AddNote,
        "ShowInfo" => Action::ShowInfo,
        "SelectModule" => Action::SelectModule,
        "TimeWindow5m" => Action::TimeWindow5m,
        "TimeWindow1h" => Action::TimeWindow1h,
        "TimeWindow6h" => Action::TimeWindow6h,
        "TimeWindow24h" => Action::TimeWindow24h,
        "TimeWindowCustom" => Action::TimeWindowCustom,
        "ZoomIn" => Action::ZoomIn,
        "ZoomOut" => Action::ZoomOut,
        "TogglePlatform" => Action::TogglePlatform,
        "EditCredentials" => Action::EditCredentials(String::new()),
        "EditConfig" => Action::EditConfig(String::new()),
        "EditUserDbConfig" => Action::EditUserDbConfig,
        "EditTuiConfig" => Action::EditTuiConfig,
        "ClearModuleConfig" => Action::ClearModuleConfig(String::new()),
        "PopOut" => Action::PopOut(String::new()),
        "RunTests" => Action::RunTests,
        "TogglePipelinePause" => Action::TogglePipelinePause,
        "ToggleStreamLive" => Action::ToggleStreamLive,
        "RemoveEngine" => Action::RemoveEngine,
        "RestartEngine" => Action::RestartEngine,
        "SplitVertical" => Action::SplitVertical,
        "SplitHorizontal" => Action::SplitHorizontal,
        "JoinPanes" => Action::JoinPanes,
        "OpenUsers" => Action::OpenUsers,
        "WindowToggle" => Action::WindowToggle,
        "OpenModuleBrowser" => Action::OpenModuleBrowser,
        "OpenProfiles" => Action::OpenProfiles,
        "CreateProfile" => Action::CreateProfile(String::new(), String::new(), String::new()),
        "DeleteProfile" => Action::DeleteProfile(String::new()),
        "RenameProfile" => Action::RenameProfile(String::new(), String::new()),
        "SetProfileActive" => Action::SetProfileActive(String::new()),
        "SetProfileStyle" => Action::SetProfileStyle(String::new(), String::new(), String::new()),
        "SetProfileModules" => Action::SetProfileModules(String::new(), Vec::new()),
        "ToggleProfileMembership" => Action::ToggleProfileMembership {
            profile: String::new(),
            module: String::new(),
        },
        "AuditApprove" => Action::AuditApprove(String::new()),
        "AuditReject" => Action::AuditReject(String::new()),
        "AuditRefresh" => Action::AuditRefresh,
        "OpenDatabaseManager" => Action::OpenDatabaseManager,
        "DbManagerRefresh" => Action::DbManagerRefresh,
        "DbCleanupPreview" => Action::DbCleanupPreview(0),
        "DbCleanup" => Action::DbCleanup(0),
        "OpenRemoteNodes" => Action::OpenRemoteNodes,
        "NodeRefresh" => Action::NodeRefresh,
        "NodeAddModules" => Action::NodeAddModules {
            node_id: String::new(),
            system_name: String::new(),
            modules: Vec::new(),
            start: true,
        },
        _ => Action::Noop,
    }
}

pub fn load_hotkeys(path: &PathBuf) -> HotkeyConfig {
    // Start from the defaults and overlay the file on top, so default
    // bindings (e.g. `E` → EditConfig) always apply unless the file rebinds
    // that key.
    let mut cfg = default_hotkeys();

    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return cfg,
    };

    let file: HotkeyFile = match serde_json::from_str(&content) {
        Ok(f) => f,
        Err(_) => return cfg,
    };

    for (key, action) in &file.nav {
        if let Some(k) = parse_key(key) {
            cfg.global.insert(k, parse_action(action));
        }
    }

    // New schema: `global_context` overlays the same global map as `nav`.
    for (key, action) in &file.global_context {
        if let Some(k) = parse_key(key) {
            cfg.global.insert(k, parse_action(action));
        }
    }

    // New schema: `window_management` lands in a "panes" window-action group.
    for (key, action) in &file.window_management {
        if let Some(k) = parse_key(key) {
            cfg.window_actions
                .entry("panes".to_string())
                .or_default()
                .insert(k, parse_action(action));
        }
    }

    for (key, action) in &file.modules {
        if let Some(k) = parse_key(key) {
            cfg.window_actions
                .entry("modules".to_string())
                .or_default()
                .insert(k, parse_action(action));
        }
    }

    for (key, action) in &file.chart {
        if let Some(k) = parse_key(key) {
            cfg.window_actions
                .entry("chart".to_string())
                .or_default()
                .insert(k, parse_action(action));
        }
    }

    for (key, action) in &file.editor {
        if let Some(k) = parse_key(key) {
            cfg.editor_actions.insert(k, parse_editor_action(action));
        }
    }

    cfg
}

/// Human-readable label for an action, used in the `<command>:[<keys>]` bars.
pub fn action_label(action: &Action) -> &'static str {
    match action {
        Action::StartModule(_) => "start",
        Action::StopModule(_) => "stop",
        Action::DeleteModule(_) => "del",
        Action::ToggleAutostart(_) => "auto",
        Action::SetAutostart(_, _) => "autostart",
        Action::ToggleLiveOnly(_) => "live-only",
        Action::ColumnSelectLeft => "col-left",
        Action::ColumnSelectRight => "col-right",
        Action::ColumnResizeLeft => "col-smaller",
        Action::ColumnResizeRight => "col-bigger",
        Action::ColumnCollapse => "col-collapse",
        Action::SetLiveOnly(_, _) => "set-live-only",
        Action::EditModulePrice(_) => "cost",
        Action::EditModuleRank(_) => "rank",
        Action::EditModuleAuthority(_) => "auth",
        Action::SetModuleAuthority(_, _) => "set-auth",
        Action::SetModulePrice(_, _) => "set-cost",
        Action::SetModuleRank(_, _) => "set-rank",
        Action::DuplicateModule(_) => "copy",
        Action::EditCredentials(_) => "creds",
        Action::EditConfig(_) => "edit",
        Action::EditUserDbConfig => "userdb-cfg",
        Action::EditTuiConfig => "tui-cfg",
        Action::ClearModuleConfig(_) => "clear",
        Action::RunTests => "test",
        Action::SelectModule => "select",
        // The users pop-out gets its own label (`users:[O]`); the per-window
        // `W` pop-out stays `popout`.
        Action::PopOut(name) if name == "users" => "users",
        Action::PopOut(_) => "popout",
        Action::UserQuery(_, _) => "userdb",
        Action::TogglePipelinePause => "pause",
        Action::ToggleStreamLive => "live",
        // `detach`, not `remove`: the row it acts on is a connection, not a
        // directory, and a hint bar that says "remove" next to `del:[d]` reads
        // as "delete the engine's files". Nothing is deleted here.
        Action::RemoveEngine => "detach",
        Action::RestartEngine => "restart",
        Action::MoveModuleStage(_, _) => "stage",
        Action::SplitVertical => "split-v",
        Action::SplitHorizontal => "split-h",
        Action::JoinPanes => "join",
        Action::WindowToggle => "window-toggle",
        Action::OpenUsers => "users",
        Action::OpenModuleBrowser => "new-module",
        Action::OpenProfiles => "profiles",
        Action::CreateProfile(_, _, _) => "profile-new",
        Action::DeleteProfile(_) => "profile-del",
        Action::RenameProfile(_, _) => "profile-rename",
        Action::SetProfileActive(_) => "profile-active",
        Action::SetProfileStyle(_, _, _) => "profile-style",
        Action::SetProfileModules(_, _) => "profile-modules",
        Action::ToggleProfileMembership { .. } => "toggle-membership",
        Action::AdoptModule(_, _) => "add",
        Action::AuditApprove(_) => "approve",
        Action::AuditReject(_) => "reject",
        Action::AuditRefresh => "audit-refresh",
        Action::OpenDatabaseManager => "database",
        Action::DbManagerRefresh => "db-refresh",
        Action::DbCleanupPreview(_) => "db-preview",
        Action::DbCleanup(_) => "db-cleanup",
        Action::OpenRemoteNodes => "nodes",
        Action::NodeRefresh => "nodes-refresh",
        Action::NodeConnect { .. } => "node-connect",
        Action::NodeAddModules { .. } => "node-add-modules",
        Action::NodeApprove(_) => "node-approve",
        Action::NodeDeny(_) => "node-deny",
        Action::NodeSetListen { .. } => "node-listen",
        Action::Quit => "quit",
        Action::FocusNext => "window-next",
        Action::FocusPrev => "window-prev",
        Action::FocusLeft => "left",
        Action::FocusRight => "right",
        Action::FocusUp => "up",
        Action::FocusDown => "down",
        Action::TimeWindow5m => "5m",
        Action::TimeWindow1h => "1h",
        Action::TimeWindow6h => "6h",
        Action::TimeWindow24h => "24h",
        Action::TimeWindowCustom => "custom",
        Action::ZoomIn => "zoom-in",
        Action::ZoomOut => "zoom-out",
        Action::TogglePlatform => "toggle",
        Action::AddNote => "note",
        Action::ShowInfo => "info",
        Action::ToggleModule => "toggle-module",
        Action::DisconnectModule => "disconnect",
        Action::Noop => "noop",
    }
}

fn key_to_str(k: &KeyEvent, concise: bool) -> String {
    let mut prefix = String::new();
    if k.modifiers.contains(KeyModifiers::CONTROL) {
        prefix.push_str("ctrl+");
    }
    if k.modifiers.contains(KeyModifiers::ALT) {
        prefix.push_str("alt+");
    }
    // A shifted letter can be shown either as the capital itself (`E`) or
    // explicitly (`shift+e` / `shift+E`), depending on the operator's
    // `concise_hotkeys` preference. Non-alphabetic shifted keys
    // (`ctrl+shift+left`) always need the prefix, because the glyph does not
    // carry the shift.
    let shifted_letter = matches!(
        k.code,
        KeyCode::Char(c) if c.is_alphabetic()
            && (k.modifiers.contains(KeyModifiers::SHIFT) || c.is_uppercase())
    );
    let carries_shift = k.modifiers.contains(KeyModifiers::SHIFT) || shifted_letter;
    // Space has no shifted glyph but is printed as `space` in concise mode and
    // `shift+space` in explicit mode.
    let concise_glyph = shifted_letter || matches!(k.code, KeyCode::Char(' '));
    if carries_shift
        && k.code != KeyCode::BackTab
        && (!concise || !concise_glyph)
    {
        prefix.push_str("shift+");
    }
    let code = match k.code {
        KeyCode::Char(' ') => "space".to_string(),
        KeyCode::Char(c) if concise && shifted_letter => c.to_uppercase().to_string(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Tab => "tab".to_string(),
        KeyCode::BackTab => "shift+tab".to_string(),
        KeyCode::Enter => "enter".to_string(),
        KeyCode::Esc => "esc".to_string(),
        KeyCode::Backspace => "backspace".to_string(),
        KeyCode::Delete => "delete".to_string(),
        KeyCode::Home => "home".to_string(),
        KeyCode::End => "end".to_string(),
        KeyCode::PageUp => "pgup".to_string(),
        KeyCode::PageDown => "pgdn".to_string(),
        KeyCode::Left => "left".to_string(),
        KeyCode::Right => "right".to_string(),
        KeyCode::Up => "up".to_string(),
        KeyCode::Down => "down".to_string(),
        other => format!("{:?}", other),
    };
    format!("{}{}", prefix, code)
}

/// Format a binding map as `<command>:[<key1|key2>], ...` in the given order
/// (any bindings not listed are appended at the end).
fn format_bindings(map: &HashMap<KeyEvent, Action>, order: &[&'static str], concise: bool) -> String {
    let mut labels: Vec<&'static str> = order.to_vec();
    for action in map.values() {
        let label = action_label(action);
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    render_labels(map, &labels, concise)
}

/// As [`format_bindings`], but ONLY for the labels asked for. A window's bar
/// advertises one global action (`pause`) from a map that also holds `quit` and
/// the focus keys; appending the unlisted ones would print that window's bar as
/// a duplicate of the status bar.
fn format_selected_bindings(map: &HashMap<KeyEvent, Action>, order: &[&'static str], concise: bool) -> String {
    render_labels(map, order, concise)
}

/// `(label, key)` pairs whose label is printed as ONE key in the bar, taken from
/// the keys bound to it — `key` is the name [`key_to_str`] writes (`"E"`,
/// `"ctrl+shift+v"`, ...).
///
/// Only for actions that deliberately have MORE than one binding, and only for
/// the bar: both keys keep working. A bar has one line and this window's action
/// row is already crowded, so `edit:[E|e]` spends it twice on one action — and
/// the whole point of binding a second key is that the operator presses the new
/// one. If the named key is not bound to that label (a rebind, or a config file
/// that omits it) every key is printed instead, so the hint can never go blank
/// for an action that still works.
type PrimaryKeys<'a> = &'a [(&'static str, &'static str)];

/// Render `order` from `map`, narrowing the labels named in `primary` to a
/// single key each.
fn format_selected_bindings_primary(
    map: &HashMap<KeyEvent, Action>,
    order: &[&'static str],
    primary: PrimaryKeys<'_>,
    concise: bool,
) -> String {
    render_labels_primary(map, order, primary, concise)
}

fn render_labels(map: &HashMap<KeyEvent, Action>, labels: &[&'static str], concise: bool) -> String {
    render_labels_primary(map, labels, &[], concise)
}

fn render_labels_primary(
    map: &HashMap<KeyEvent, Action>,
    labels: &[&'static str],
    primary: PrimaryKeys<'_>,
    concise: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    for label in labels {
        let mut keys: Vec<String> = map
            .iter()
            .filter(|(_, a)| action_label(a) == *label)
            .map(|(k, _)| key_to_str(k, concise))
            .collect();
        if keys.is_empty() {
            continue;
        }
        keys.sort();
        keys.dedup();
        if let Some((_, want)) = primary.iter().find(|(l, _)| l == label) {
            if keys.iter().any(|k| k == want) {
                keys = vec![want.to_string()];
            }
        }
        parts.push(format!("{}:[{}]", label, keys.join("|")));
    }
    parts.join(", ")
}

impl HotkeyConfig {
    /// Global (nav) bindings as `<command>:[<keys>], ...`.
    pub fn format_global(&self) -> String {
        format_bindings(&self.global, &["quit", "window-next", "split-v", "split-h", "join"], self.concise_hotkeys)
    }

    /// A subset of the global (nav) bindings, by label, as `<command>:[<keys>]`.
    /// A window's own bar uses this to advertise a GLOBAL action it cannot
    /// bind for itself (`format_window` only ever sees `window_actions`), so the
    /// hint goes through the same wrapped bar as every other one instead of
    /// being hardcoded into the window. Only the labels asked for are printed.
    pub fn format_global_actions(&self, order: &[&'static str]) -> String {
        format_selected_bindings(&self.global, order, self.concise_hotkeys)
    }

    /// A window's bindings as `<command>:[<keys>], ...`.
    pub fn format_window(&self, name: &str, order: &[&'static str]) -> String {
        let map = self.window_actions.get(name).cloned().unwrap_or_default();
        format_bindings(&map, order, self.concise_hotkeys)
    }

    /// A window's bindings, ONLY for the labels asked for, with the labels
    /// named in `primary` narrowed to the one key the operator is most likely
    /// to press (see [`PrimaryKeys`]).
    ///
    /// [`HotkeyConfig::format_window`] appends every binding in the window's
    /// map that the order list did not name, which is right for a static bar
    /// but wrong for one that narrows to the selected row: the "hidden" actions
    /// would print anyway, and the bar would advertise keys the app refuses to
    /// dispatch on that row.
    pub fn format_window_selected(
        &self,
        name: &str,
        order: &[&'static str],
        primary: PrimaryKeys<'_>,
    ) -> String {
        let map = self.window_actions.get(name).cloned().unwrap_or_default();
        format_selected_bindings_primary(&map, order, primary, self.concise_hotkeys)
    }
}

fn parse_editor_action(s: &str) -> EditorAction {
    match s {
        "MoveUp" => EditorAction::MoveUp,
        "MoveDown" => EditorAction::MoveDown,
        "CursorLeft" => EditorAction::CursorLeft,
        "CursorRight" => EditorAction::CursorRight,
        "Commit" => EditorAction::Commit,
        "SaveExit" => EditorAction::SaveExit,
        _ => EditorAction::SaveExit,
    }
}

/// Default config-editor bindings: j/k + w/s + arrows navigate, ←/→ move the
/// cursor, Enter commits, Esc saves + exits.
fn default_editor_actions() -> HashMap<KeyEvent, EditorAction> {
    let mut m = HashMap::new();
    m.insert(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::empty()), EditorAction::MoveDown);
    m.insert(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::empty()), EditorAction::MoveDown);
    m.insert(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), EditorAction::MoveDown);
    m.insert(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::empty()), EditorAction::MoveUp);
    m.insert(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::empty()), EditorAction::MoveUp);
    m.insert(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()), EditorAction::MoveUp);
    m.insert(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()), EditorAction::CursorLeft);
    m.insert(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()), EditorAction::CursorRight);
    m.insert(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), EditorAction::Commit);
    m.insert(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), EditorAction::SaveExit);
    m
}

/// Bind a shifted letter BOTH as a bare uppercase character and with the SHIFT
/// modifier, because terminals differ in how they report a capital.
fn insert_shifted(
    map: &mut HashMap<KeyEvent, Action>,
    ch: char,
    action: Action,
) {
    map.insert(
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()),
        action.clone(),
    );
    map.insert(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::SHIFT), action);
}

pub fn default_hotkeys() -> HotkeyConfig {
    let mut global = HashMap::new();
    // Window focus is Tab / Shift+Tab only.
    // hjkl + arrows are window-internal navigation handled by each window.
    // NOTE: Ctrl+C is deliberately NOT bound to quit — in a terminal it is the
    // copy shortcut, so quitting on it breaks copy/paste. Exit with double-Esc
    // (handled by the app) or `q`.
    global.insert(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()), Action::FocusNext);
    global.insert(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), Action::FocusPrev);
    global.insert(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty()), Action::Quit);
    // Pane management (the BSP layout): Ctrl+v splits the focused pane
    // vertically, Ctrl+h horizontally, Ctrl+w joins it into its sibling. These
    // read as "vim split" mnemonics and collide with no existing binding.
    global.insert(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL), Action::SplitVertical);
    global.insert(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL), Action::SplitHorizontal);
    global.insert(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL), Action::JoinPanes);
    // Shift+T opens the view-type dropdown for the focused pane (the "window
    // toggle" — switch what window a pane shows). Same as clicking the `[v]`
    // header or Ctrl+T; Shift+T is unbound elsewhere (Ctrl+Tab was the first
    // choice but terminals and tmux contest it for their own window switching).
    global.insert(KeyEvent::new(KeyCode::Char('T'), KeyModifiers::SHIFT), Action::WindowToggle);
    // `p` → pause/resume the engine's dispatch gate. Global, because the gate
    // is engine-wide: an operator must be able to resume from any window, not
    // just the modules one. `p` was chosen for the mnemonic and because it is
    // bound nowhere else — not in this map, and not handled by any window's
    // internal key handling (which uses hjkl, arrows, w and 1-5) — so it
    // collides with no existing binding.
    global.insert(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::empty()), Action::TogglePipelinePause);
    // `o` toggles the engine's manual stream-liveness override ("on/off"), so
    // live-only modules can be exercised without an actual stream. `o` is bound
    // nowhere else (Ctrl+o opens a prompt link, but bare `o` is free).
    global.insert(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::empty()), Action::ToggleStreamLive);
    // Shift+N pops out the FOCUSED pane from anywhere, so every view (not just
    // log/chart/modules/logo) gets the same keyboard path the header [N] uses.
    insert_shifted(&mut global, 'N', Action::PopOut(String::new()));
    // Shift+A opens the add-module/window browser from any window.
    insert_shifted(&mut global, 'A', Action::OpenModuleBrowser);
    // `U` opens the user database's own config editor (its rank decay / score
    // divisor). Global, like the pause toggle, so it works from any window; `U`
    // is free (not bound elsewhere) and reads as "User DB".
    global.insert(KeyEvent::new(KeyCode::Char('U'), KeyModifiers::SHIFT), Action::EditUserDbConfig);
    // `Ctrl+Shift+T` opens the TUI's own config editor (launch_engine /
    // auto_start / terminal_emulator). Plain `T` (Shift+T) is the window toggle
    // (view-type dropdown), so the TUI-config editor moves to Ctrl+Shift+T to
    // keep the "T = TUI config" mnemonic without clashing. Global like `U`, so
    // it works from any window.
    global.insert(KeyEvent::new(KeyCode::Char('T'), KeyModifiers::CONTROL | KeyModifiers::SHIFT), Action::EditTuiConfig);
    // Module Manager actions. Shifted letters are bound BOTH as a bare
    // uppercase character and with the SHIFT modifier, because terminals differ
    // in how they report a capital. Lowercase `a`/`c`/`d`/`r`/`s`/`w` are now
    // free for navigation, so they must never trigger a module action.
    let mut module_actions = HashMap::new();
    // Every module action is Shift+<letter> so lowercase letters stay free for
    // navigation. Start is Shift+Space, stop is `X`.
    module_actions.insert(
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT),
        Action::StartModule(String::new()),
    );
    insert_shifted(&mut module_actions, 'X', Action::StopModule(String::new()));
    insert_shifted(&mut module_actions, 'D', Action::DeleteModule(String::new()));
    // `S` toggles autostart now that start moved to Shift+Space.
    insert_shifted(&mut module_actions, 'S', Action::ToggleAutostart(String::new()));
    // Column manipulation: works at any scroll position. Left/Right (or
    // h/l/a/d) select a column, Shift+Left/Right resize it, Shift+H collapses
    // it. These are window-internal (the modules window's `handle_key` does
    // the work); the bindings here surface them in the hotkey config and the
    // hint bar.
    module_actions.insert(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()), Action::ColumnSelectLeft);
    module_actions.insert(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()), Action::ColumnSelectRight);
    module_actions.insert(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT), Action::ColumnResizeLeft);
    module_actions.insert(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT), Action::ColumnResizeRight);
    insert_shifted(&mut module_actions, 'H', Action::ColumnCollapse);
    // `Shift+L` toggles live-only (start automatically only while a stream is
    // live). `L` is free in the modules window (the add-module browser uses it
    // only inside its own modal link/move step, which consumes every key).
    insert_shifted(&mut module_actions, 'L', Action::ToggleLiveOnly(String::new()));
    // `C` opens the cost (points) editor and `R` the minimum-rank (0-1) editor.
    // Duplicate is `Y`, clear is `B`.
    insert_shifted(&mut module_actions, 'C', Action::EditModulePrice(String::new()));
    insert_shifted(&mut module_actions, 'R', Action::EditModuleRank(String::new()));
    // `G` opens the permissions popup (the authority gate).
    insert_shifted(&mut module_actions, 'G', Action::EditModuleAuthority(String::new()));
    insert_shifted(&mut module_actions, 'Y', Action::DuplicateModule(String::new()));
    insert_shifted(&mut module_actions, 'B', Action::ClearModuleConfig(String::new()));
    // Credentials moved off `C` (now cost) and `K` (stage move up) to `I`.
    insert_shifted(&mut module_actions, 'I', Action::EditCredentials(String::new()));
    // `E` opens the config editor; lowercase `e` is deliberately no longer
    // bound (it is not a navigation key either, it is simply free).
    insert_shifted(&mut module_actions, 'E', Action::EditConfig(String::new()));
    // `N` pops the window out ("new window" = pop out). Moved off `W`.
    insert_shifted(&mut module_actions, 'N', Action::PopOut(String::new()));
    // Ctrl+R restarts the engine, `Z` removes it from the TUI. Detach moved
    // from `X` to `Z` so `X` can be stop; `Z` sits next to `X` on the bottom
    // row, and a mis-hit between the two is refused on the engine row with a
    // log line, so the worst case is a message, not a kill.
    module_actions.insert(
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        Action::RestartEngine,
    );
    insert_shifted(&mut module_actions, 'Z', Action::RemoveEngine);
    // Run tests moved off `T` (global window toggle) to `V` ("verify").
    insert_shifted(&mut module_actions, 'V', Action::RunTests);
    // `O` opens the users panel ("open users") so `U` stays the global
    // user-db config editor.
    insert_shifted(&mut module_actions, 'O', Action::OpenUsers);
    // `A` opens the add-module folder browser ("add module").
    insert_shifted(&mut module_actions, 'A', Action::OpenModuleBrowser);
    // `P` opens the module profiles manager. Shift+P is free in the modules
    // map and global map; it reads as "profiles".
    insert_shifted(&mut module_actions, 'P', Action::OpenProfiles);
    // `M` opens the database manager (inspect targets, stats cleanup preview /
    // execute). Shift+M is free in the modules and global maps.
    insert_shifted(&mut module_actions, 'M', Action::OpenDatabaseManager);
    // `F` opens the Remote Nodes panel ("fleet"). `N` is already the add-module
    // browser and every other mnemonic letter is taken; `F` is free in both
    // the modules and global maps.
    insert_shifted(&mut module_actions, 'F', Action::OpenRemoteNodes);

    let mut chart_actions = HashMap::new();
    chart_actions.insert(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::empty()), Action::TimeWindow5m);
    chart_actions.insert(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::empty()), Action::TimeWindow1h);
    chart_actions.insert(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::empty()), Action::TimeWindow6h);
    chart_actions.insert(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::empty()), Action::TimeWindow24h);
    chart_actions.insert(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::empty()), Action::TimeWindowCustom);
    chart_actions.insert(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::empty()), Action::ZoomIn);
    chart_actions.insert(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::empty()), Action::ZoomOut);
    chart_actions.insert(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), Action::TogglePlatform);
    chart_actions.insert(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty()), Action::TogglePlatform);
    // `N` pops the chart out. Both modifier forms, as with the modules window.
    chart_actions.insert(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::empty()), Action::PopOut("chart".to_string()));
    chart_actions.insert(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT), Action::PopOut("chart".to_string()));

    let mut window_actions = HashMap::new();
    window_actions.insert("modules".to_string(), module_actions);
    window_actions.insert("chart".to_string(), chart_actions);
    // The audit view: `a` approves the selected held message, `x` rejects it,
    // `r` re-fetches the list. Navigation (j/k/g/G/pgup/pgdn) is handled inside
    // the window. The trailing payload is filled from the window's selection by
    // `fill_window_action`, exactly like a module action's name.
    let mut audit_actions = HashMap::new();
    audit_actions.insert(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()), Action::AuditApprove(String::new()));
    audit_actions.insert(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty()), Action::AuditReject(String::new()));
    audit_actions.insert(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::empty()), Action::AuditRefresh);
    window_actions.insert("audit".to_string(), audit_actions);

    HotkeyConfig {
        global,
        window_actions,
        editor_actions: default_editor_actions(),
        concise_hotkeys: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_keymap_schema_loads() {
        // The NEW_UI spec schema: global_context + window_management.
        let dir = std::env::temp_dir().join(format!("ck-hotkeys-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hotkey_config.json");
        std::fs::write(&path, r#"{
            "global_context": {
                "Tab": "FocusNext",
                "Ctrl+v": "SplitVertical",
                "Ctrl+h": "SplitHorizontal",
                "Ctrl+w": "JoinPanes"
            },
            "window_management": {
                "Ctrl+t": "FocusNext"
            }
        }"#).unwrap();
        let cfg = load_hotkeys(&path);
        assert_eq!(
            cfg.global.get(&KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            Some(&Action::SplitVertical)
        );
        assert_eq!(
            cfg.global.get(&KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL)),
            Some(&Action::SplitHorizontal)
        );
        assert_eq!(
            cfg.global.get(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL)),
            Some(&Action::JoinPanes)
        );
        // window_management landed in the "panes" group.
        assert!(
            cfg.window_actions.get("panes").is_some(),
            "window_management must populate the panes group"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_t_binds_window_toggle_by_default_and_from_file() {
        // Default: Shift+T opens the view-type dropdown (window toggle).
        let cfg = default_hotkeys();
        assert_eq!(
            cfg.global.get(&KeyEvent::new(KeyCode::Char('T'), KeyModifiers::SHIFT)),
            Some(&Action::WindowToggle)
        );
        // Shift+T was the TUI-config editor; it moves to Ctrl+Shift+T.
        assert_eq!(
            cfg.global.get(&KeyEvent::new(KeyCode::Char('T'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)),
            Some(&Action::EditTuiConfig)
        );
        // And WindowToggle parses from the new-schema file like any other
        // global action.
        let dir = std::env::temp_dir().join(format!("ck-hotkeys-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hotkey_config.json");
        std::fs::write(&path, r#"{
            "global_context": {
                "Shift+T": "WindowToggle"
            }
        }"#).unwrap();
        let cfg = load_hotkeys(&path);
        assert_eq!(
            cfg.global.get(&KeyEvent::new(KeyCode::Char('T'), KeyModifiers::SHIFT)),
            Some(&Action::WindowToggle)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn e_binds_editconfig_and_defaults_survive_the_file() {
        let cfg = load_hotkeys(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"),
        );
        let modules = cfg.window_actions.get("modules").expect("modules map");
        // `E` → EditConfig (lowercase `e` was deliberately removed).
        assert!(modules.contains_key(&KeyEvent::new(KeyCode::Char('E'), KeyModifiers::empty())));
        assert!(!modules.contains_key(&KeyEvent::new(KeyCode::Char('e'), KeyModifiers::empty())));
        assert!(modules
            .values()
            .any(|a| matches!(a, Action::EditConfig(_))));
        // A default binding NOT in the file still survives the merge:
        // `O` → OpenUsers (the users panel as a sub-window) is a default that
        // the file may omit.
        assert!(modules
            .values()
            .any(|a| matches!(a, Action::OpenUsers)));
        // `y` duplicates the selected module; `b` clears its config.
        assert!(modules
            .values()
            .any(|a| matches!(a, Action::DuplicateModule(_))));
        assert!(modules
            .values()
            .any(|a| matches!(a, Action::ClearModuleConfig(_))));
    }

    #[test]
    fn editor_bindings_load_from_the_key_map() {
        let cfg = load_hotkeys(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"),
        );
        let j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::empty());
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
        assert_eq!(cfg.editor_action(&j), Some(EditorAction::MoveDown));
        assert_eq!(cfg.editor_action(&esc), Some(EditorAction::SaveExit));
    }

    #[test]
    fn o_binds_open_users_in_modules_window() {
        let cfg = load_hotkeys(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"),
        );
        let modules = cfg.window_actions.get("modules").expect("modules map");
        let o = KeyEvent::new(KeyCode::Char('O'), KeyModifiers::SHIFT);
        // `Shift+O` opens the users panel as a SUB-WINDOW (focus an existing
        // top_users pane), not a detached pop-out. `Shift+U` stays the global
        // user-db config editor.
        assert_eq!(modules.get(&o), Some(&Action::OpenUsers));
        // And it renders the `users` label in the hotkey bar.
        assert_eq!(action_label(&Action::OpenUsers), "users");
        assert_eq!(action_label(&Action::PopOut("log".to_string())), "popout");
        let bar = cfg.format_window("modules", &["start", "stop", "del", "auto", "creds", "edit", "test", "select"]);
        assert!(bar.contains("users:[O]"), "bar: {}", bar);
    }

    #[test]
    fn p_binds_the_pipeline_pause_toggle_globally() {
        let cfg = load_hotkeys(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"),
        );
        let p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::empty());
        assert_eq!(cfg.global.get(&p), Some(&Action::TogglePipelinePause));
        // The default alone is enough — the keymap file merely restates it.
        assert_eq!(
            default_hotkeys().global.get(&p),
            Some(&Action::TogglePipelinePause)
        );
        // The name round-trips, so the file entry is a real binding and not a
        // silent Noop.
        assert_eq!(parse_action("TogglePipelinePause"), Action::TogglePipelinePause);
        assert_eq!(action_label(&Action::TogglePipelinePause), "pause");
        // Global actions advertise themselves in the status bar and can be
        // pulled into a window's own wrapped bar.
        assert!(cfg.format_global().contains("pause:[p]"), "status bar: {}", cfg.format_global());
        assert_eq!(cfg.format_global_actions(&["pause"]), "pause:[p]");
        // A label with no such global binding yields nothing (no dangling
        // "pause:[]" in a bar).
        assert_eq!(cfg.format_global_actions(&["nope"]), "");
    }

    #[test]
    fn shifted_module_hotkeys_match_lowercase_with_shift_too() {
        let cfg = default_hotkeys();
        let shift_space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT);
        assert!(matches!(
            cfg.window_action("modules", &shift_space),
            Some(Action::StartModule(_))
        ));
        // Shift+S toggles autostart now that start moved to Shift+Space.
        for s in [
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Char('S'), KeyModifiers::empty()),
            KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT),
        ] {
            assert!(matches!(
                cfg.window_action("modules", &s),
                Some(Action::ToggleAutostart(_))
            ));
        }
        let upper_shift_x = KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT);
        assert!(matches!(
            cfg.window_action("modules", &upper_shift_x),
            Some(Action::StopModule(_))
        ));
    }

    #[test]
    fn lowercase_navigation_never_triggers_shifted_actions() {
        let cfg = default_hotkeys();
        for ch in ['w', 'a', 's', 'd', 'h', 'j', 'k', 'l'] {
            let k = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
            assert_eq!(
                cfg.global_action(&k),
                None,
                "lowercase '{}' must not trigger a global action",
                ch
            );
            assert_eq!(
                cfg.window_action("modules", &k),
                None,
                "lowercase '{}' must not trigger a module action",
                ch
            );
        }
        // Shift+Space starts; Shift+S toggles autostart.
        assert!(matches!(
            cfg.window_action(
                "modules",
                &KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT)
            ),
            Some(Action::StartModule(_))
        ));
        for s in [
            KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Char('S'), KeyModifiers::empty()),
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::SHIFT),
        ] {
            assert!(matches!(
                cfg.window_action("modules", &s),
                Some(Action::ToggleAutostart(_))
            ));
        }
        // Raw uppercase Shift+N pops out; lowercase w/Shift+W do not.
        assert_eq!(
            cfg.global_action(&KeyEvent::new(KeyCode::Char('N'), KeyModifiers::empty())),
            Some(&Action::PopOut(String::new()))
        );
        assert_eq!(
            cfg.global_action(&KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)),
            Some(&Action::PopOut(String::new()))
        );
        assert_eq!(
            cfg.global_action(&KeyEvent::new(KeyCode::Char('W'), KeyModifiers::SHIFT)),
            None
        );
    }

    #[test]
    fn the_pause_toggle_key_collides_with_nothing() {
        let cfg = load_hotkeys(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"),
        );
        let p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::empty());
        // No window section may claim `p`, or the global binding would shadow it
        // (global keys are matched before the focused window's own handling).
        for (window, map) in &cfg.window_actions {
            assert!(
                !map.contains_key(&p),
                "'p' is also bound in the {} section: {:?}",
                window,
                map.get(&p)
            );
        }
        assert!(!cfg.editor_actions.contains_key(&p));
    }

    // ── the capital keys: E (edit), R (restart engine), X (remove engine) ──

    fn keymap() -> HotkeyConfig {
        load_hotkeys(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"))
    }

    /// All the shifted module actions are bound BOTH ways (a bare capital and
    /// capital+SHIFT), because terminals differ in how they report a capital.
    #[test]
    fn shifted_module_actions_are_bound_both_ways() {
        let cfg = keymap();
        let modules = cfg.window_actions.get("modules").expect("modules map");
        let check = |ch: char, want: fn(&Action) -> bool| {
            for mods in [KeyModifiers::SHIFT, KeyModifiers::empty()] {
                let got = modules.get(&KeyEvent::new(KeyCode::Char(ch), mods));
                assert!(
                    got.map(want).unwrap_or(false),
                    "'{}' with {:?} has the wrong binding: {:?}",
                    ch,
                    mods,
                    got
                );
            }
        };
        check('X', |a| matches!(a, Action::StopModule(_)));
        assert!(matches!(
            modules.get(&KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT)),
            Some(Action::StartModule(_))
        ));
        check('D', |a| matches!(a, Action::DeleteModule(_)));
        check('S', |a| matches!(a, Action::ToggleAutostart(_)));
        check('L', |a| matches!(a, Action::ToggleLiveOnly(_)));
        check('C', |a| matches!(a, Action::EditModulePrice(_)));
        check('R', |a| matches!(a, Action::EditModuleRank(_)));
        check('G', |a| matches!(a, Action::EditModuleAuthority(_)));
        check('I', |a| matches!(a, Action::EditCredentials(_)));
        check('E', |a| matches!(a, Action::EditConfig(_)));
        check('N', |a| matches!(a, Action::PopOut(_)));
        check('V', |a| matches!(a, Action::RunTests));
        check('A', |a| matches!(a, Action::OpenModuleBrowser));
        check('O', |a| matches!(a, Action::OpenUsers));
        // `K` and `W` are no longer module actions (K reaches stage move up,
        // W reaches column scroll/navigation).
        for ch in ['K', 'W'] {
            for mods in [KeyModifiers::SHIFT, KeyModifiers::empty()] {
                assert!(
                    !modules.contains_key(&KeyEvent::new(KeyCode::Char(ch), mods)),
                    "'{}' must stay free in the modules map",
                    ch
                );
            }
        }
        check('P', |a| matches!(a, Action::OpenProfiles));
        check('Z', |a| matches!(a, Action::RemoveEngine));
        // Ctrl+R restarts the engine (moved off plain R, now EditModuleRank).
        assert_eq!(
            modules.get(&KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            Some(&Action::RestartEngine)
        );
        // The DEFAULTS alone are enough, so a deleted or replaced keymap file
        // cannot lose the binding the operator asked for.
        let defaults = default_hotkeys();
        let d = defaults.window_actions.get("modules").expect("default modules map");
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT)),
            Some(Action::EditConfig(_))
        ));
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT)),
            Some(Action::EditModuleAuthority(_))
        ));
        assert_eq!(
            d.get(&KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            Some(&Action::RestartEngine)
        );
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SHIFT)),
            Some(&Action::RemoveEngine)
        ));
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT)),
            Some(Action::StopModule(_))
        ));
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SHIFT)),
            Some(Action::RunTests)
        ));
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)),
            Some(Action::PopOut(_))
        ));
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT)),
            Some(Action::OpenModuleBrowser)
        ));
        assert!(matches!(
            defaults.global.get(&KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)),
            Some(Action::PopOut(_))
        ));
        assert!(matches!(
            defaults.global.get(&KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT)),
            Some(Action::OpenModuleBrowser)
        ));
        assert!(matches!(
            d.get(&KeyEvent::new(KeyCode::Char('O'), KeyModifiers::SHIFT)),
            Some(Action::OpenUsers)
        ));
        // The names round-trip, so the file entries are real bindings and not
        // silent `Noop`s.
        assert_eq!(parse_action("EditConfig"), Action::EditConfig(String::new()));
        assert_eq!(parse_action("EditModuleAuthority"), Action::EditModuleAuthority(String::new()));
        assert_eq!(parse_action("ToggleAutostart"), Action::ToggleAutostart(String::new()));
        assert_eq!(parse_action("ToggleLiveOnly"), Action::ToggleLiveOnly(String::new()));
        assert_eq!(parse_action("EditUserDbConfig"), Action::EditUserDbConfig);
        assert_eq!(parse_action("EditTuiConfig"), Action::EditTuiConfig);
        assert_eq!(parse_action("OpenProfiles"), Action::OpenProfiles);
        assert_eq!(parse_action("RestartEngine"), Action::RestartEngine);
        assert_eq!(parse_action("RemoveEngine"), Action::RemoveEngine);
        assert_eq!(parse_action("PopOut"), Action::PopOut(String::new()));
        // The labels the hint bar prints.
        assert_eq!(action_label(&Action::RestartEngine), "restart");
        assert_eq!(action_label(&Action::RemoveEngine), "detach");
        assert_eq!(action_label(&Action::OpenProfiles), "profiles");
        assert_eq!(action_label(&Action::EditModuleAuthority(String::new())), "auth");
        assert_eq!(action_label(&Action::SetModuleAuthority(String::new(), 2)), "set-auth");
        assert_eq!(action_label(&Action::ToggleAutostart(String::new())), "auto");
        assert_eq!(action_label(&Action::SetAutostart(String::new(), true)), "autostart");
        assert_eq!(action_label(&Action::ToggleLiveOnly(String::new())), "live-only");
        assert_eq!(action_label(&Action::SetLiveOnly(String::new(), true)), "set-live-only");
    }

    /// The shifted module keys must not land on a global or editor binding
    /// (global keys are matched before the focused window), and lowercase WASD
    /// must never trigger a module action now that it is navigation.
    #[test]
    fn the_shifted_keys_collide_with_nothing() {
        let cfg = keymap();
        let modules = cfg.window_actions.get("modules").expect("modules map");
        for ch in ['E', 'R', 'X', 'Z', 'V', 'O', 'P', 'S', 'D', 'A', 'L', 'C', 'G', 'I', 'N', 'Y', 'B'] {
            for mods in [KeyModifiers::SHIFT, KeyModifiers::empty()] {
                let k = KeyEvent::new(KeyCode::Char(ch), mods);
                // Global Shift+N (pop out) and Shift+A (new module) mirror the
                // same module bindings; every other shifted module key is
                // absent from the global map.
                if let Some(global_action) = cfg.global.get(&k) {
                    assert_eq!(
                        Some(global_action),
                        modules.get(&k),
                        "'{}' is bound globally to a different action",
                        ch
                    );
                }
                assert_eq!(cfg.editor_actions.get(&k), None, "'{}' is bound in the editor", ch);
                for (window, map) in &cfg.window_actions {
                    // `N` is intentionally the chart's pop-out as well.
                    let intentional = ch == 'N' && window == "chart";
                    if window != "modules" && !intentional {
                        assert!(
                            !map.contains_key(&k),
                            "'{}' is also bound in the {} section: {:?}",
                            ch,
                            window,
                            map.get(&k)
                        );
                    }
                }
            }
        }
        // `K` and `W` are no longer popped out or credentials anywhere.
        for ch in ['K', 'W'] {
            for mods in [KeyModifiers::SHIFT, KeyModifiers::empty()] {
                let k = KeyEvent::new(KeyCode::Char(ch), mods);
                assert_eq!(cfg.global.get(&k), None, "'{}' must not be global", ch);
                for (window, map) in &cfg.window_actions {
                    assert!(
                        !map.contains_key(&k),
                        "'{}' must not be bound in the {} section: {:?}",
                        ch,
                        window,
                        map.get(&k)
                    );
                }
            }
        }
        // Lowercase WASD is navigation, not a module action.
        for ch in ['w', 'a', 's', 'd'] {
            let k = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
            assert_eq!(modules.get(&k), None, "lowercase '{}' must not be a module action", ch);
        }
        // Every former lowercase module action is now shifted and its lowercase
        // form is free.
        for ch in ['x', 't', 'n', 'u'] {
            assert_eq!(
                modules.get(&KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty())),
                None,
                "lowercase '{}' must be free",
                ch
            );
        }
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT)), Some(Action::StopModule(_))), "X");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT)), Some(Action::ClearModuleConfig(_))), "B");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SHIFT)), Some(Action::RunTests)), "V");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)), Some(Action::PopOut(_))), "N");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT)), Some(Action::OpenModuleBrowser)), "A");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT)), Some(Action::ToggleAutostart(_))), "S");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT)), Some(Action::EditCredentials(_))), "I");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('O'), KeyModifiers::SHIFT)), Some(Action::OpenUsers)), "O");
        assert!(matches!(modules.get(&KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT)), Some(Action::DuplicateModule(_))), "Y");
        // `p` stays global and `q` still quits.
        assert_eq!(cfg.global.get(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::empty())), Some(&Action::TogglePipelinePause));
        assert_eq!(cfg.global.get(&KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty())), Some(&Action::Quit));
    }

    /// `edit` has two modifier forms, but both print as the same `E`, so the
    /// bar is not doubled. The primary narrowing still works.
    #[test]
    fn the_hint_bar_prints_one_key_for_shifted_bindings() {
        let cfg = keymap();
        let labels = ["start", "stop", "edit"];
        let all = cfg.format_window_selected("modules", &labels, &[]);
        assert!(all.contains("edit:[E]"), "bar: {}", all);
        assert!(all.contains("start:[space]"), "bar: {}", all);
        let one = cfg.format_window_selected("modules", &labels, &[("edit", "E")]);
        assert!(one.contains("edit:[E]"), "bar: {}", one);
        // A primary NOT bound to the label still prints the real key.
        let stale = cfg.format_window_selected("modules", &labels, &[("edit", "ctrl+alt+q")]);
        assert!(stale.contains("edit:[E]"), "bar: {}", stale);
    }

    #[test]
    fn shift_a_opens_module_browser_globally_and_in_modules() {
        let cfg = default_hotkeys();
        for mods in [KeyModifiers::empty(), KeyModifiers::SHIFT] {
            let a = KeyEvent::new(KeyCode::Char('A'), mods);
            assert_eq!(cfg.global.get(&a), Some(&Action::OpenModuleBrowser));
            assert_eq!(
                cfg.window_actions.get("modules").and_then(|m| m.get(&a)),
                Some(&Action::OpenModuleBrowser)
            );
            assert_eq!(cfg.global_action(&a), Some(&Action::OpenModuleBrowser));
        }
        // Lowercase a stays free.
        let lower = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty());
        assert_eq!(cfg.global_action(&lower), None);
        assert_eq!(cfg.window_action("modules", &lower), None);
        // The file keymap keeps both the global and module A bindings.
        let file = keymap();
        let a = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::empty());
        assert_eq!(file.global_action(&a), Some(&Action::OpenModuleBrowser));
        assert_eq!(file.window_action("modules", &a), Some(&Action::OpenModuleBrowser));
    }

    #[test]
    fn global_shift_n_pops_out_the_focused_view() {
        let cfg = default_hotkeys();
        for mods in [KeyModifiers::empty(), KeyModifiers::SHIFT] {
            assert_eq!(
                cfg.global.get(&KeyEvent::new(KeyCode::Char('N'), mods)),
                Some(&Action::PopOut(String::new())),
                "N with {mods:?} must pop out the focused pane"
            );
            assert_eq!(
                cfg.window_actions
                    .get("modules")
                    .and_then(|m| m.get(&KeyEvent::new(KeyCode::Char('N'), mods))),
                Some(&Action::PopOut(String::new()))
            );
            assert_eq!(
                cfg.window_actions
                    .get("chart")
                    .and_then(|m| m.get(&KeyEvent::new(KeyCode::Char('N'), mods))),
                Some(&Action::PopOut("chart".to_string()))
            );
        }
        // No W binding pops out anymore.
        for mods in [KeyModifiers::empty(), KeyModifiers::SHIFT] {
            let w = KeyEvent::new(KeyCode::Char('W'), mods);
            assert_eq!(cfg.global.get(&w), None, "W is no longer global popout");
            assert_eq!(cfg.window_action("modules", &w), None);
            assert_eq!(cfg.window_action("chart", &w), None);
        }
    }

    #[test]
    fn required_shifted_bindings_and_no_popout_on_nav_keys() {
        let cfg = keymap();
        let modules = cfg.window_actions.get("modules").expect("modules map");
        // Shift+Space start.
        assert!(matches!(
            modules.get(&KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT)),
            Some(Action::StartModule(_))
        ));
        // Shift+K/I/J are not credentials/popout and not intercepted globally.
        for ch in ['K', 'J', 'I'] {
            let k = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::SHIFT);
            assert_eq!(cfg.global.get(&k), None, "{} must reach the window", ch);
            assert_eq!(cfg.editor_actions.get(&k), None, "{} must reach the window", ch);
        }
        assert_eq!(
            modules.get(&KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT)),
            None,
            "Shift+K must reach the modules window for stage move up"
        );
        assert_eq!(
            modules.get(&KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT)),
            None,
            "Shift+J must reach the modules window for stage move down"
        );
        assert!(matches!(
            modules.get(&KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT)),
            Some(Action::EditCredentials(_))
        ));
        // Shift+Up/Down arrows must not be popout.
        for code in [KeyCode::Up, KeyCode::Down] {
            let k = KeyEvent::new(code, KeyModifiers::SHIFT);
            assert_eq!(cfg.global_action(&k), None, "Shift+arrow is not global");
            assert_eq!(cfg.window_action("modules", &k), None, "Shift+arrow reaches window");
        }
    }

    #[test]
    fn concise_hotkeys_controls_shifted_letter_rendering() {
        let mut cfg = keymap();
        cfg.concise_hotkeys = true;
        let concise = cfg.format_window("modules", &["edit", "start"]);
        assert!(concise.contains("edit:[E]"), "concise: {}", concise);
        assert!(concise.contains("start:[space]"), "concise: {}", concise);
        // Shifted LETTERS collapse to their capital (no `shift+`); arrow keys
        // with Shift (the column-resize bindings) have no concise glyph, so
        // they still spell out `shift+left`/`shift+right`. Shift+Space is
        // concise as `space`.
        assert!(!concise.contains("shift+E") && !concise.contains("shift+space"), "concise: {}", concise);

        cfg.concise_hotkeys = false;
        let explicit = cfg.format_window("modules", &["edit", "start"]);
        assert!(explicit.contains("edit:[shift+E]"), "explicit: {}", explicit);
        assert!(explicit.contains("start:[shift+space]"), "explicit: {}", explicit);

        // A lower-case character carrying SHIFT also spells out the modifier.
        let mut map = HashMap::new();
        map.insert(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::SHIFT),
            Action::EditModuleAuthority(String::new()),
        );
        cfg.concise_hotkeys = false;
        let lower = render_labels(&map, &["auth"], false);
        assert_eq!(lower, "auth:[shift+a]");
        cfg.concise_hotkeys = true;
        let lower = render_labels(&map, &["auth"], true);
        assert_eq!(lower, "auth:[A]");
    }
}
