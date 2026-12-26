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
    /// Open the add-module chooser dialog in the modules window (`N`): choose
    /// between "Local module" (the add-module folder browser) and "Remote node"
    /// (the Remote Nodes panel).
    OpenAddMenu,
    /// Open the add-module folder browser in the modules window. The window
    /// owns the browser state; the dispatcher only opens it at the configured
    /// modules directory.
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
        "OpenAddMenu" => Action::OpenAddMenu,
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
        Action::OpenAddMenu => "add",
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

/// Default config-editor bindings: w/s + arrows move rows, a/d + arrows move
/// the cursor, Enter commits, Esc saves + exits.
fn default_editor_actions() -> HashMap<KeyEvent, EditorAction> {
    let mut m = HashMap::new();
    m.insert(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::empty()), EditorAction::MoveDown);
    m.insert(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), EditorAction::MoveDown);
    m.insert(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::empty()), EditorAction::MoveUp);
    m.insert(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()), EditorAction::MoveUp);
    m.insert(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()), EditorAction::CursorLeft);
    m.insert(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()), EditorAction::CursorLeft);
    m.insert(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::empty()), EditorAction::CursorRight);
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
    // Lowercase w/a/s/d and arrows are window-internal navigation handled by
    // each window. NOTE: Ctrl+C is deliberately NOT bound to quit — in a
    // terminal it is the copy shortcut, so quitting on it breaks copy/paste.
    // Exit with double-Esc (handled by the app) or `q`.
    global.insert(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()), Action::FocusNext);
    global.insert(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), Action::FocusPrev);
    global.insert(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty()), Action::Quit);
    // Pane management: Ctrl+v splits vertically, Ctrl+h horizontally, Ctrl+w
    // joins into the sibling. Ctrl+t pops the focused pane out into its own
    // terminal window.
    global.insert(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL), Action::SplitVertical);
    global.insert(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL), Action::SplitHorizontal);
    global.insert(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL), Action::JoinPanes);
    global.insert(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL), Action::PopOut(String::new()));
    // Shift+N opens the add-module chooser (Local module / Remote node) in the
    // modules window from any focused window.
    insert_shifted(&mut global, 'N', Action::OpenAddMenu);

    // Module Manager actions. Only the 60%-keyboard-compatible subset is bound:
    // lowercase w/a/s/d + arrows navigate, Shift+(w/a/s/d|arrows) moves/resizes,
    // Enter edits the highlighted cell, and the few shifted letters below.
    let mut module_actions = HashMap::new();
    insert_shifted(&mut module_actions, 'N', Action::OpenAddMenu);
    insert_shifted(&mut module_actions, 'T', Action::RunTests);
    insert_shifted(&mut module_actions, 'P', Action::OpenProfiles);
    insert_shifted(&mut module_actions, 'C', Action::DuplicateModule(String::new()));
    module_actions.insert(
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::SHIFT),
        Action::DeleteModule(String::new()),
    );
    // Shift+Left/Right resize the highlighted column (window-internal; the
    // bindings surface in the hotkey config; Shift+A/D are handled in-window).
    module_actions.insert(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT), Action::ColumnResizeLeft);
    module_actions.insert(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT), Action::ColumnResizeRight);

    let chart_actions = HashMap::new();

    let mut window_actions = HashMap::new();
    window_actions.insert("modules".to_string(), module_actions);
    window_actions.insert("chart".to_string(), chart_actions);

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

    fn key(c: char, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), mods)
    }

    fn keymap() -> HotkeyConfig {
        load_hotkeys(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"))
    }

    #[test]
    fn the_new_keymap_schema_loads() {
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
        assert!(cfg.window_actions.get("panes").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_defaults_are_the_60_percent_scheme_only() {
        let cfg = default_hotkeys();
        assert_eq!(cfg.global.get(&KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())), Some(&Action::FocusNext));
        assert_eq!(cfg.global.get(&KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)), Some(&Action::FocusPrev));
        assert_eq!(cfg.global.get(&key('q', KeyModifiers::empty())), Some(&Action::Quit));
        assert_eq!(cfg.global.get(&key('v', KeyModifiers::CONTROL)), Some(&Action::SplitVertical));
        assert_eq!(cfg.global.get(&key('h', KeyModifiers::CONTROL)), Some(&Action::SplitHorizontal));
        assert_eq!(cfg.global.get(&key('w', KeyModifiers::CONTROL)), Some(&Action::JoinPanes));
        assert_eq!(cfg.global.get(&key('t', KeyModifiers::CONTROL)), Some(&Action::PopOut(String::new())));
        for mods in [KeyModifiers::empty(), KeyModifiers::SHIFT] {
            assert_eq!(cfg.global.get(&key('N', mods)), Some(&Action::OpenAddMenu));
        }
        // No old global extras.
        for (ch, mods) in [
            ('p', KeyModifiers::empty()),
            ('o', KeyModifiers::empty()),
            ('U', KeyModifiers::SHIFT),
            ('T', KeyModifiers::SHIFT),
            ('T', KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            ('A', KeyModifiers::SHIFT),
            ('N', KeyModifiers::empty()),
        ] {
            let a = cfg.global.get(&key(ch, mods));
            if ch == 'N' && mods == KeyModifiers::empty() {
                // Shift+N is normalized to bare uppercase N + OpenAddMenu.
                assert_eq!(a, Some(&Action::OpenAddMenu));
            } else {
                assert!(a.is_none(), "extra global hotkey {ch} {mods:?} -> {a:?}");
            }
        }
        // Ctrl+T is popout now, not window toggle.
        assert_eq!(cfg.window_action("modules", &key('T', KeyModifiers::SHIFT)), Some(&Action::RunTests));
    }

    #[test]
    fn module_defaults_only_have_the_new_actions() {
        let cfg = default_hotkeys();
        let modules = cfg.window_actions.get("modules").expect("modules map");
        for ch in ['N', 'T', 'P', 'C'] {
            for mods in [KeyModifiers::SHIFT, KeyModifiers::empty()] {
                let a = modules.get(&key(ch, mods));
                assert!(a.is_some(), "{ch} {mods:?} missing");
                let allowed = matches!(
                    a,
                    Some(Action::OpenAddMenu)
                        | Some(Action::RunTests)
                        | Some(Action::OpenProfiles)
                        | Some(Action::DuplicateModule(_))
                );
                assert!(allowed, "{ch} {mods:?} wrong: {a:?}");
            }
        }
        assert_eq!(
            modules.get(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::SHIFT)),
            Some(&Action::DeleteModule(String::new()))
        );
        assert_eq!(
            modules.get(&KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT)),
            Some(&Action::ColumnResizeLeft)
        );
        assert_eq!(
            modules.get(&KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT)),
            Some(&Action::ColumnResizeRight)
        );
        // Every binding in the modules map is one of the allowed set.
        for (k, a) in modules {
            assert!(
                matches!(
                    a,
                    Action::OpenAddMenu
                        | Action::RunTests
                        | Action::OpenProfiles
                        | Action::DuplicateModule(_)
                        | Action::DeleteModule(_)
                        | Action::ColumnResizeLeft
                        | Action::ColumnResizeRight
                ),
                "unexpected module binding {k:?} -> {a:?}"
            );
        }
        // Old module actions are gone, including lowercase nav.
        for (ch, mods) in [
            ('X', KeyModifiers::SHIFT),
            ('D', KeyModifiers::SHIFT),
            ('S', KeyModifiers::SHIFT),
            ('L', KeyModifiers::SHIFT),
            ('R', KeyModifiers::SHIFT),
            ('G', KeyModifiers::SHIFT),
            ('I', KeyModifiers::SHIFT),
            ('E', KeyModifiers::SHIFT),
            ('Z', KeyModifiers::SHIFT),
            ('V', KeyModifiers::SHIFT),
            ('O', KeyModifiers::SHIFT),
            ('A', KeyModifiers::SHIFT),
            ('M', KeyModifiers::SHIFT),
            ('F', KeyModifiers::SHIFT),
            ('Y', KeyModifiers::SHIFT),
            ('B', KeyModifiers::SHIFT),
            ('H', KeyModifiers::SHIFT),
            ('r', KeyModifiers::CONTROL),
            (' ', KeyModifiers::SHIFT),
            ('w', KeyModifiers::empty()),
            ('a', KeyModifiers::empty()),
            ('s', KeyModifiers::empty()),
            ('d', KeyModifiers::empty()),
        ] {
            assert!(
                cfg.window_action("modules", &key(ch, mods)).is_none(),
                "old module hotkey {ch} {mods:?} still bound"
            );
        }
    }

    #[test]
    fn chart_default_map_is_empty() {
        let cfg = default_hotkeys();
        let chart = cfg.window_actions.get("chart").expect("chart map");
        assert!(chart.is_empty(), "chart defaults must be empty: {chart:?}");
        assert!(cfg.window_actions.get("audit").is_none(), "audit defaults must be empty");
    }

    #[test]
    fn editor_bindings_use_wasd_and_arrows_without_hjkl() {
        let cfg = keymap();
        for (ch, want) in [('w', EditorAction::MoveUp), ('s', EditorAction::MoveDown), ('a', EditorAction::CursorLeft), ('d', EditorAction::CursorRight)] {
            assert_eq!(cfg.editor_action(&key(ch, KeyModifiers::empty())), Some(want));
        }
        for (code, want) in [
            (KeyCode::Up, EditorAction::MoveUp),
            (KeyCode::Down, EditorAction::MoveDown),
            (KeyCode::Left, EditorAction::CursorLeft),
            (KeyCode::Right, EditorAction::CursorRight),
        ] {
            assert_eq!(cfg.editor_action(&KeyEvent::new(code, KeyModifiers::empty())), Some(want));
        }
        assert_eq!(cfg.editor_action(&KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())), Some(EditorAction::Commit));
        assert_eq!(cfg.editor_action(&KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())), Some(EditorAction::SaveExit));
        for ch in ['j', 'k', 'h', 'l'] {
            assert_eq!(cfg.editor_action(&key(ch, KeyModifiers::empty())), None, "editor alias {ch} must be gone");
        }
    }

    #[test]
    fn action_names_round_trip_and_labels_are_readable() {
        assert_eq!(parse_action("OpenAddMenu"), Action::OpenAddMenu);
        assert_eq!(parse_action("RunTests"), Action::RunTests);
        assert_eq!(parse_action("OpenProfiles"), Action::OpenProfiles);
        assert_eq!(parse_action("DuplicateModule"), Action::DuplicateModule(String::new()));
        assert_eq!(parse_action("DeleteModule"), Action::DeleteModule(String::new()));
        assert_eq!(parse_action("PopOut"), Action::PopOut(String::new()));
        assert_eq!(action_label(&Action::OpenAddMenu), "add");
        assert_eq!(action_label(&Action::RunTests), "test");
        assert_eq!(action_label(&Action::OpenProfiles), "profiles");
        assert_eq!(action_label(&Action::DuplicateModule(String::new())), "copy");
        assert_eq!(action_label(&Action::DeleteModule(String::new())), "del");
        assert_eq!(action_label(&Action::PopOut(String::new())), "popout");
    }

    #[test]
    fn shifted_bindings_render_and_resolve_case_insensitively() {
        let cfg = keymap();
        let modules = cfg.window_actions.get("modules").expect("modules map");
        // Both terminal encodings reach the same action.
        assert_eq!(modules.get(&key('C', KeyModifiers::SHIFT)), Some(&Action::DuplicateModule(String::new())));
        assert_eq!(modules.get(&key('C', KeyModifiers::empty())), Some(&Action::DuplicateModule(String::new())));
        assert_eq!(
            cfg.window_action("modules", &key('c', KeyModifiers::SHIFT)),
            Some(&Action::DuplicateModule(String::new()))
        );
        assert_eq!(
            cfg.window_action("modules", &KeyEvent::new(KeyCode::Backspace, KeyModifiers::SHIFT)),
            Some(&Action::DeleteModule(String::new()))
        );
        // Concise rendering prints capitals, explicit spells shift+.
        assert_eq!(cfg.format_global_actions(&["popout"]), "popout:[ctrl+t]");
        let bad = cfg.format_window("modules", &["add", "test", "profiles", "copy", "del"]);
        assert!(bad.contains("add:[N]"), "bar: {bad}");
        assert!(bad.contains("test:[T]"), "bar: {bad}");
        assert!(bad.contains("profiles:[P]"), "bar: {bad}");
        assert!(bad.contains("copy:[C]"), "bar: {bad}");
        assert!(bad.contains("del:[shift+backspace]"), "bar: {bad}");
    }
}
