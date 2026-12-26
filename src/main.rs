mod app;
mod bsp;
mod colors;
mod cores;
mod db;
mod fuzzy;
mod rank_chart;
mod event;
mod hotkeys;
mod layout;
mod paths;
mod plugins;
mod supervisor;
mod tts;
mod windows;
mod ws_client;
mod ws_server;

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use ratatui::Terminal;
use tokio::sync::{mpsc, broadcast};

use app::{AppState, CredentialSession, PaneHeaderButton, PendingPrompt, WindowId};
use cockatiel_client::proto::{Prompt, PromptFieldKind, PromptType};
use cockatiel_client::PromptKind;
use colors::load_colors;
use event::AppEvent;
use hotkeys::{action_label, load_hotkeys, Action, AdoptMode};
use ws_client::{WsClient, WsCommand, WsEvent};
use ws_server::WsServer;

fn find_engine_addr() -> (String, u16, u32) {
    // Try config.json first
    for path in &["../config.json", "config.json"] {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(config) = serde_json::from_str::<serde_json::Value>(&content) {
                // A `config.json` that names NONE of these is not this file. The
                // TUI keeps its own `config.json` in the same directory (for
                // `launch_engine`), and answering from it would return the
                // built-in defaults — the port the engine actually bound would
                // never be discovered, and the failure is silent because the
                // defaults look plausible.
                let has_addr_key = ["engine_ip", "engine_port", "engine_pin"]
                    .iter()
                    .any(|k| config.get(*k).is_some());
                if !has_addr_key {
                    continue;
                }
                let ip = config.get("engine_ip").and_then(|v| v.as_str()).unwrap_or("127.0.0.1").to_string();
                let port = config.get("engine_port").and_then(|v| v.as_u64()).unwrap_or(1111) as u16;
                let pin = config.get("engine_pin").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                return (ip, port, pin);
            }
        }
    }
    // The engine's own config.json uses "port"; the PIN (a secret) lives in
    // the engine's .env as COCKATIEL_PIN, with a legacy config.json fallback.
    for path in &["../cockatiel_engine-rs/config.json", "cockatiel_engine-rs/config.json"] {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(config) = serde_json::from_str::<serde_json::Value>(&content) {
                let port = config.get("port").and_then(|v| v.as_u64()).unwrap_or(1111) as u16;
                let env_path = path.replace("config.json", ".env");
                let pin = supervisor::read_env_value(std::path::Path::new(&env_path), "COCKATIEL_PIN")
                    .and_then(|v| v.parse().ok())
                    .or_else(|| config.get("paring_pin").and_then(|v| v.as_u64()).map(|v| v as u32))
                    .unwrap_or(0);
                return ("127.0.0.1".into(), port, pin);
            }
        }
    }
    // Try .env
    for path in &["../.env", ".env"] {
        if let Ok(content) = std::fs::read_to_string(path) {
            let mut ip = "127.0.0.1".to_string();
            let mut port = 1111u16;
            let mut pin = 0u32;
            for line in content.lines() {
                let line = line.trim();
                if let Some(val) = line.strip_prefix("ENGINE_IP=") {
                    ip = val.to_string();
                } else if let Some(val) = line.strip_prefix("ENGINE_PORT=") {
                    port = val.parse().unwrap_or(1111);
                } else if let Some(val) = line.strip_prefix("PIN=") {
                    pin = val.parse().unwrap_or(0);
                }
            }
            return (ip, port, pin);
        }
    }
    ("127.0.0.1".into(), 1111, 0)
}

/// The command line, parsed.
///
/// Hand-rolled on purpose (no arg crate) and kept in the same shape the loop
/// always had: a flag that takes a value consumes the NEXT argument, a flag that
/// does not consumes only itself, and an unrecognised argument is stepped over
/// rather than treated as an error. `None` is meaningful throughout — it is how
/// "not given on the command line" is spelled, which is what lets a config
/// default decide. In particular there is no short flag for either engine
/// switch: `-p` is `--pin` and `-i` is `--ip`, and the long names are the ones
/// an operator reads in `--help`-less help.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CliArgs {
    pub detached_window: Option<String>,
    pub ws_parent_addr: Option<String>,
    pub ws_parent_token: Option<String>,
    pub override_ip: Option<String>,
    pub override_port: Option<u16>,
    pub override_pin: Option<u32>,
    /// `--with-engine` → `Some(true)`, `--no-engine` → `Some(false)`, neither →
    /// `None` (the config decides). The LAST one given wins, so
    /// `--no-engine --with-engine` means what it reads as.
    pub engine_launch: Option<bool>,
    /// `--install-root <path>`: run from a self-contained install root instead
    /// of the monorepo layout (see [`crate::paths`]). `None` falls back to
    /// `COCKATIEL_HOME`, then exe detection, then the legacy layout.
    pub install_root: Option<PathBuf>,
    /// `--modules-dir <path>`: override just the modules directory (installed
    /// modules may live outside the install root).
    pub modules_dir: Option<PathBuf>,
    /// `--dev` / `-d`: dev mode. Propagated to the engine + every module via
    /// `COCKATIEL_DEV`, which makes each component read/reset `dev-<config>`
    /// (seeded from `default-<config>`) so config changes never persist.
    pub dev: bool,
    /// `--noclear`: in dev mode, do NOT reset the dev configs at startup (so
    /// changes made in a dev run persist to the next one).
    pub noclear: bool,
}

fn parse_cli(args: &[String]) -> CliArgs {
    let mut out = CliArgs::default();
    let mut i = 0;
    while i < args.len() {
        // A flag with a value: the value is the next argument, if there is one.
        // A trailing `--port` with nothing after it is stepped over rather than
        // panicking, exactly as before.
        let take = |i: &mut usize| -> Option<String> {
            match args.get(*i + 1) {
                Some(v) => {
                    *i += 2;
                    Some(v.clone())
                }
                None => {
                    *i += 1;
                    None
                }
            }
        };
        if args[i] == "--detached" {
            out.detached_window = take(&mut i);
        } else if args[i] == "--ws-addr" {
            out.ws_parent_addr = take(&mut i);
        } else if args[i] == "--ws-token" {
            out.ws_parent_token = take(&mut i);
        } else if args[i] == "--ip" || args[i] == "-i" {
            out.override_ip = take(&mut i);
        } else if args[i] == "--port" || args[i] == "-p" {
            out.override_port = take(&mut i).and_then(|v| v.parse().ok());
        } else if args[i] == "--pin" {
            out.override_pin = take(&mut i).and_then(|v| v.parse().ok());
        } else if args[i] == "--install-root" {
            out.install_root = take(&mut i).map(PathBuf::from);
        } else if args[i] == "--modules-dir" {
            out.modules_dir = take(&mut i).map(PathBuf::from);
        } else if args[i] == "--with-engine" {
            // No value: these two SWITCH, they are not `--flag value`.
            out.engine_launch = Some(true);
            i += 1;
        } else if args[i] == "--no-engine" {
            out.engine_launch = Some(false);
            i += 1;
        } else if args[i] == "--dev" || args[i] == "-d" {
            out.dev = true;
            i += 1;
        } else if args[i] == "--noclear" {
            out.noclear = true;
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

/// Whether the TUI should LAUNCH the engine at startup.
///
/// The precedence is the whole contract: the flag wins (an operator who typed it
/// meant it), then the TUI's own `config.json`, then the built-in default.
/// The default is `true` and it is not negotiable by omission — starting
/// without the engine is the special case, and it is what the flag and the
/// config key are for.
///
/// Pure so the precedence is pinned by tests instead of only being observable by
/// starting the app and looking for a process.
pub fn should_launch_engine(flag: Option<bool>, config_default: Option<bool>) -> bool {
    flag.unwrap_or(config_default.unwrap_or(true))
}

/// The startup launch decision: launch only when we intend to AND the port is
/// not already answering.
///
/// Both inputs are needed. `already_up` alone would launch over an engine
/// somebody else is running (two engines, one port, the second crash-looping);
/// `should_launch` alone would fight a `--no-engine` operator by starting the
/// very process they said not to start.
pub fn engine_start_decision(already_up: bool, should_launch: bool) -> bool {
    should_launch && !already_up
}

/// Map a pop-out window id (`WindowId::name`) to the view it hosts. Kept as a
/// pure helper so every pop-out name is tested, including the views that do
/// not have their own dedicated key binding.
fn detached_view(name: &str) -> crate::bsp::ViewType {
    use crate::bsp::ViewType;
    match name {
        "log" => ViewType::Logs,
        "modules" => ViewType::ModuleManager,
        "chart" => ViewType::EngineGraph,
        "metrics" => ViewType::Metrics,
        "prompts" => ViewType::Prompts,
        "users" => ViewType::TopUsers,
        "stream_manager" => ViewType::StreamManager,
        "user_management" => ViewType::UserManagement,
        "audit" => ViewType::Audit,
        "timeline" => ViewType::Timeline,
        "logo" => ViewType::CockatielInfo,
        _ => ViewType::CockatielInfo,
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let cli = parse_cli(&args[1..]);
    if cli.dev {
        // Dev mode: propagate to the engine + every module via env inheritance
        // so the whole tree reads/resets `dev-<config>` (seeded from
        // `default-<config>`) and nothing persists between runs.
        std::env::set_var("COCKATIEL_DEV", "1");
        if cli.noclear {
            // Keep the dev configs as-is (don't reset at startup) so edits from
            // a prior dev run survive into this one.
            std::env::set_var("COCKATIEL_NOCLEAR", "1");
        }
        eprintln!("[dev] dev mode ON — configs {}", if cli.noclear { "KEPT (no reset)" } else { "reset to defaults each run" });
    }
    // Resolve the install layout FIRST: every path accessor below
    // (`tui_dir`, `engine_dir`, the module discovery dir) reads this cache.
    crate::paths::init(cli.install_root.clone(), cli.modules_dir.clone());
    let detached_window = cli.detached_window;
    let ws_parent_addr = cli.ws_parent_addr;
    let ws_parent_token = cli.ws_parent_token;
    let override_ip = cli.override_ip;
    let override_port = cli.override_port;
    let override_pin = cli.override_pin;

    let config_dir = crate::supervisor::tui_dir();
    // First run after the split: adopt any pre-existing config/rank chart from
    // the checkout or install root into ~/.cockatiel. Never overwrites.
    crate::supervisor::migrate_user_config();
    // Dev mode resets the TUI's own config/layout/hotkeys from their factory
    // defaults each run (no-ops outside dev).
    cockatiel_client::devcfg::reset_if_dev(config_dir.join("config.json"));
    cockatiel_client::devcfg::reset_if_dev(config_dir.join("layout.json"));
    cockatiel_client::devcfg::reset_if_dev(config_dir.join("hotkey_config.json"));
    // The TUI's own config, next to hotkey_config.json / color_config.json. The
    // writer runs first so a fresh install (an empty directory, or one whose
    // config.json predates a key) gets the default rather than silently
    // falling back to it.
    let tui_config_path = cockatiel_client::devcfg::resolve(config_dir.join("config.json"));
    supervisor::ensure_tui_config(&tui_config_path);
    if let Ok(content) = std::fs::read_to_string(&tui_config_path) {
        cockatiel_client::devcfg::ensure_factory_default(config_dir.join("config.json"), &content);
    }
    let config_launch_engine = supervisor::read_launch_engine_default(&tui_config_path);
    // The flag beats the config, which beats the built-in default (launch the
    // engine). Resolved ONCE, here, so the flag's effect is a value the launch
    // site reads rather than a second launch site.
    let should_launch = should_launch_engine(cli.engine_launch, config_launch_engine);

    let hotkey_path = cockatiel_client::devcfg::resolve(config_dir.join("hotkey_config.json"));
    let mut hotkeys = load_hotkeys(&hotkey_path);
    hotkeys.concise_hotkeys = supervisor::read_concise_hotkeys(&tui_config_path);
    // Colours come from the `colorscheme` object in the TUI's own config.json,
    // with the legacy sibling `color_config.json` still merged underneath it.
    let colors = load_colors(&tui_config_path);

    let (mut ip, mut port, mut pin) = find_engine_addr();
    if let Some(v) = override_ip { ip = v; }
    if let Some(v) = override_port { port = v; }
    if let Some(v) = override_pin { pin = v; }

    // ── Supervisor: launch engine + plugins (only in engine mode) ──
    let mut supervisor = crate::supervisor::ProcessTable::new();
    let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
    if detached_window.is_none() {
        // Harden secrets left world-readable by older non-atomic writers before
        // anything reads or rewrites them.
        supervisor::remediate_secret_file_permissions();
        // Prefer engine config values for port/pin, BUT explicit CLI overrides
        // (--port/--pin) win — a user pointing at a remote/renumbered engine
        // must be able to override the local config.json.
        if let Some((ep, epin)) = supervisor::read_engine_addr() {
            if override_port.is_none() {
                port = ep;
            }
            if override_pin.is_none() {
                pin = epin;
            }
        }

        // The user database is provisioned by the RUN LOOP, not here: a fresh
        // checkout has no compiled user-db binary, so it is built on demand in
        // the background while the engine (launched below, paused) reports
        // BLOCKED until the service is reachable. Building it here would either
        // block the UI or fail silently before the log window exists.

        // Ensure the engine is running (launch if not already reachable).
        //
        // TWO independent questions, deliberately not collapsed: the probe is
        // about the PORT (is somebody's engine already listening?) and
        // `should_launch` is about INTENT (`--with-engine` / `--no-engine` /
        // the config default). So `--no-engine` does not stop the TUI from
        // CONNECTING to an engine someone else is running — it only stops this
        // process from starting one — and `--with-engine` still does not launch
        // a second engine over a live one.
        let engine_up = std::net::TcpStream::connect_timeout(
            &format!("127.0.0.1:{}", port).parse().unwrap(),
            std::time::Duration::from_millis(300),
        ).is_ok();
        // The gate is on THIS `if` and nothing else: the user database above and
        // the module registration below are unaffected by it. A TUI pointed at
        // somebody else's engine still needs its user database, and the engine
        // itself still needs the database and the modules.
        if engine_start_decision(engine_up, should_launch) {
            match supervisor::launch_engine() {
                Ok(child) => {
                    let pid = child.id();
                    supervisor.insert(
                        "engine".to_string(),
                        Arc::new(Mutex::new(supervisor::ManagedProcess {
                            child,
                            terminal_window: None,
                            terminal_pidfile: None,
                        })),
                    );
                    eprintln!("[supervisor] Launched engine (pid {})", pid);
                    // Wait for the engine to write its config (port/pin) AND its
                    // TLS cert, so plugins + the TUI itself can connect over WSS.
                    // Explicit CLI overrides still win over the fresh config.
                    for _ in 0..20 {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        if let Some((ep, epin)) = supervisor::read_engine_addr() {
                            if override_port.is_none() {
                                port = ep;
                            }
                            if override_pin.is_none() {
                                pin = epin;
                            }
                            break;
                        }
                    }
                }
                Err(e) => eprintln!("[supervisor] Engine launch failed: {}", e),
            }
        }

        // Point the TUI's own engine connection (and any module it launches)
        // at the engine's TLS cert so everything speaks WSS. Set for this
        // process — the supervisor also sets it on each module's Command.
        if let Some(cert) = supervisor::engine_tls_cert_path() {
            std::env::set_var("COCKATIEL_TLS_CERT", cert);
        }

        plugins = discover_all_plugins();
        for plugin in &plugins {
            // Register + add to ordering so the engine approves and routes.
            // NOTE: modules are intentionally NOT auto-launched at startup —
            // every module starts disabled; start them from the modules window.
            let position = plugin.manifest.capabilities.clone();
            supervisor::register_module(&plugin.manifest.name, &position, 100);
            supervisor::add_to_ordering(&plugin.manifest.name, &position, 100);
            // Prepare every module's data dir now, not just when it is first
            // launched. The engine may have created a connection-only
            // config.json already; this merges in the module's real
            // `module_specific` defaults for all modules.
            let _ = crate::paths::prepare_module_data_dir(
                &plugin.manifest.name,
                &plugin.directory,
            );
        }
    }

    // A panic must never leave the operator's terminal stuck in raw mode /
    // alternate screen: restore it best-effort from a panic hook so even a
    // stack-unwinding crash (which skips the normal teardown below) gets a
    // usable terminal back. The restore calls are process-global and safe to
    // run even if raw mode was never entered (disable_raw_mode on a normal
    // terminal is a no-op).
    std::panic::set_hook(Box::new(|info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            std::io::stdout(),
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
        let _ = std::io::stdout().flush();
        let _ = execute!(std::io::stdout(), Show);
        let payload = info
            .payload()
            .downcast_ref::<String>()
            .map(|s| s.as_str())
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("<non-string panic payload>");
        eprintln!("\n[Cockatiel] TUI panicked: {}", payload);
        if let Some(loc) = info.location() {
            eprintln!("[Cockatiel] at {}:{}:{}", loc.file(), loc.line(), loc.column());
        }
        eprintln!("[Cockatiel] run with RUST_BACKTRACE=1 for a backtrace");
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    // EnableBracketedPaste makes the terminal deliver pasted text as a single
    // `Event::Paste` (so pasting a key/stream id works reliably) instead of a
    // rapid burst of individual keys.
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = AppState::new(colors, hotkeys);
    // The configured terminal emulator: prefer the discovered `terminal_emulators`
    // toggle map (first enabled in discovery order) in the TUI's config.json,
    // then the legacy `terminal_emulator` string, else the system default.
    state.terminal_emulator =
        supervisor::first_enabled_terminal_emulator(&tui_config_path)
            .or_else(|| supervisor::read_terminal_emulator(&tui_config_path));
    // The audit pane's row count, read from the same config file (backfilled by
    // `ensure_tui_config` above). Falls back to the shipped default only if the
    // key is missing/unreadable, so a bad edit never requests zero rows.
    state.audit_limit = supervisor::read_audit_limit(&tui_config_path)
        .unwrap_or(crate::db::DEFAULT_AUDIT_LIMIT);
    // The chart's initial window, from the same config file. Missing/invalid
    // values fall back to the shipped 16h default.
    state.stats.chart_time = supervisor::read_chart_window(&tui_config_path);
    // The support/donation URL advertised by the autostart pop-up, from the
    // same config file. Missing/non-string = no URL (the note still shows).
    state.support_url = supervisor::read_support_url(&tui_config_path).unwrap_or_default();
    // Periodic module rescan cadence, from the same config file. Only the
    // embedded launcher owns discovery; a detached pop-out has no plugin list.
    let module_rescan_secs = if detached_window.is_none() {
        supervisor::read_module_rescan_secs(&tui_config_path)
            .unwrap_or(supervisor::DEFAULT_MODULE_RESCAN_SECS)
    } else {
        0
    };

    // Auto-rebuild channel: a crashed module's name is sent here and the main
    // loop rebuilds + relaunches it (capped to avoid infinite loops).
    let (rebuild_tx, rebuild_rx) = mpsc::unbounded_channel::<String>();
    state.rebuild_tx = Some(rebuild_tx);

    // Runtime-crash channel: a module that died AFTER connecting is recovered
    // through the crash ladder (restart → rebuild → rollback, unlimited retries).
    let (restart_tx, restart_rx) = mpsc::unbounded_channel::<String>();
    state.restart_tx = Some(restart_tx);

    // Crash-ladder relaunch channel: `handle_crash` schedules the relaunch on a
    // background task (exponential backoff), which reports back here with the
    // module + launch mode when the backoff elapses — so the main loop never
    // blocks for the backoff.
    let (retry_tx, retry_rx) =
        mpsc::unbounded_channel::<(String, supervisor::LaunchMode)>();
    state.retry_tx = Some(retry_tx);

    // Launch channel: background tasks resolve module launches (building if
    // needed) and report back, so a cold build never blocks the UI loop.
    let (launch_tx, launch_rx) =
        mpsc::unbounded_channel::<(String, Result<(String, Vec<String>), String>)>();
    state.launch_tx = Some(launch_tx);

    if let Some(ref window_name) = detached_window {
        // Detached mode: only show one window. The window's view becomes the
        // active window so its border/title colors render as focused.
        let view = detached_view(window_name);
        state.tree = crate::bsp::single_tree(view);
        state.sync_active_window();
    } else {
        // Embedded mode: restore the persisted BSP layout if present, else the
        // default 5-pane tree. Save on exit.
        let layout_path = cockatiel_client::devcfg::resolve(config_dir.join("layout.json"));
        state.layout_path = Some(layout_path.clone());
        state.tree = crate::bsp::LayoutTree::load(&layout_path)
            .unwrap_or_else(crate::bsp::default_tree);
        state.sync_active_window();
    }

    let (ws_event_tx, mut ws_event_rx) = mpsc::unbounded_channel::<WsEvent>();
    let (ws_command_tx, ws_command_rx) = mpsc::unbounded_channel::<WsCommand>();

    // WS server for sub-windows
    let ws_server = WsServer::new().await;
    let ws_addr = ws_server.addr;
    let ws_auth_token = ws_server.auth_token.clone();
    let (ws_broadcast_tx, _) = broadcast::channel::<WsEvent>(64);
    let ws_server_cmd_tx = ws_command_tx.clone();
    ws_server.start(ws_broadcast_tx.subscribe(), ws_server_cmd_tx);

    // Create WS client — parent mode if --ws-addr provided, else engine mode
    let mut ws_client = if let (Some(ref parent_addr), Some(ref parent_token)) = (&ws_parent_addr, &ws_parent_token) {
        WsClient::new_as_child(parent_addr.clone(), parent_token.clone(), ws_event_tx, ws_command_rx)
    } else {
        WsClient::new(ip, port, pin, ws_event_tx, ws_command_rx)
    };
    // ONE switch, two ends: the app raises it when the operator removes the
    // engine, the client task reads it between connection attempts. Both
    // constructors make their own `Arc`, so handing the app's over here is what
    // makes them the same flag — without this the removal would clear the TUI's
    // state and the client would keep dialling, which is the orphan the whole
    // mechanism exists to prevent.
    ws_client.stopped = state.engine_detached.clone();
    tokio::spawn(async move {
        ws_client.run().await;
    });

    let result = run_app(
        &mut terminal,
        &mut state,
        &mut ws_event_rx,
        ws_command_tx,
        ws_broadcast_tx,
        ws_addr,
        ws_auth_token,
        &mut supervisor,
        plugins,
        port,
        rebuild_rx,
        restart_rx,
        retry_rx,
        launch_rx,
        detached_window.is_none(),
        module_rescan_secs,
    ).await;

    // Tear down everything the TUI owns before exiting. If the operator chose
    // "no" on the quit prompt, leave the engine + modules running: drop the
    // handles without killing them (ManagedProcess has no kill-on-drop), so the
    // supervised stack keeps serving.
    let supervised = supervisor.drain();
    if state.keep_engine_on_exit {
        eprintln!("[supervisor] leaving the engine + modules running (operator kept them)");
        drop(supervised);
    } else {
        for (name, proc) in supervised {
            let mut proc = proc.lock().unwrap();
            eprintln!("[supervisor] Killing {} (pid {})", name, proc.pid());
            proc.kill();
        }
    }

    // Close any pop-out windows BEFORE releasing the terminal: each detached
    // window is its own process talking to this one, so leaving them open means
    // they immediately start failing to reconnect (and the ws client now exits
    // on its own, but the window should not linger regardless).
    {
        let popouts: Vec<String> = state.popped_out.iter().cloned().collect();
        if !popouts.is_empty() {
            crate::supervisor::close_popout_windows(&popouts);
        }
    }

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture, DisableBracketedPaste)?;
    terminal.show_cursor()?;

    if let Err(err) = result {
        eprintln!("Error: {}", err);
    }

    Ok(())
}

/// A step in the user-database provisioning task's report back to the UI loop.
enum UserDbProvision {
    /// A line to surface in the log window (build started / finished).
    Log(String),
    /// The binary is ready; the main loop should launch it (it owns the
    /// ProcessTable so the child is reaped on teardown). Sent again if the
    /// service dies, so it is supervised, not one-shot.
    Launch,
    /// Provisioning failed (build error, spawn error) — surfaced in the log.
    Failed(String),
}

/// Ensure the user-database binary exists and keep signalling the UI loop to
/// launch it while the port is down. A LOOP, not a one-shot: if the service
/// dies the engine blocks again, so the task must notice and ask for a relaunch.
///
/// Runs OFF the UI loop: the first build of a fresh checkout can take minutes,
/// and the engine reports BLOCKED the whole time (the badge tells the operator
/// why). `cargo`'s output is CAPTURED, never inherited — a child writing to the
/// tty while the alternate screen is active would scribble over the UI.
async fn provision_user_db(tx: mpsc::UnboundedSender<UserDbProvision>) {
    let mut built = false;
    loop {
        let up = std::net::TcpStream::connect_timeout(
            &format!("127.0.0.1:{}", supervisor::USER_DB_DEFAULT_PORT).parse().unwrap(),
            Duration::from_millis(300),
        )
        .is_ok();
        if up {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }

        if !built && crate::paths::user_db_binary().is_none() {
            built = true;
            let dir = supervisor::user_db_dir();
            let _ = tx.send(UserDbProvision::Log(format!(
                "[supervisor] user database not built — building it now (cargo build --release in {})",
                dir.display()
            )));
            let build_dir = dir.clone();
            match tokio::task::spawn_blocking(move || build_user_db(&build_dir)).await {
                Ok(Ok(())) => {
                    let _ = tx.send(UserDbProvision::Log(
                        "[supervisor] user database built".to_string(),
                    ));
                }
                Ok(Err(e)) => {
                    let _ = tx.send(UserDbProvision::Failed(e));
                    // Don't hot-loop a broken build; back off and retry.
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    built = false;
                    continue;
                }
                Err(e) => {
                    let _ = tx.send(UserDbProvision::Failed(format!("build task panicked: {}", e)));
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    built = false;
                    continue;
                }
            }
        }

        let _ = tx.send(UserDbProvision::Launch);
        // Give the freshly-spawned service a moment to bind before re-checking;
        // this also bounds the relaunch rate if it dies immediately.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Run `cargo build --release` for the user database, capturing its output.
fn build_user_db(dir: &std::path::Path) -> Result<(), String> {
    let output = std::process::Command::new("cargo")
        .args(["build", "--release"])
        .current_dir(dir)
        .output()
        .map_err(|e| format!("could not run cargo build in {}: {}", dir.display(), e))?;
    if output.status.success() {
        return Ok(());
    }
    // The last few stderr lines carry the actual compile error.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = stderr.lines().rev().take(6).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    Err(format!(
        "cargo build --release failed ({}) in {}:\n{}",
        output.status,
        dir.display(),
        tail.join("\n")
    ))
}

/// Apply one provisioning event: log it, or launch the service (and register the
/// child so teardown reaps it).
fn handle_user_db_provision(
    ev: UserDbProvision,
    state: &mut AppState,
    supervisor: &mut supervisor::ProcessTable,
) {
    match ev {
        UserDbProvision::Log(line) => supervisor_log(state, line),
        UserDbProvision::Failed(e) => {
            supervisor_log(state, format!("[supervisor] user database unavailable: {}", e));
        }
        UserDbProvision::Launch => {
            // If a previous child is still running, leave it. If it has EXITED
            // (a crash), reap it and relaunch — otherwise the engine would stay
            // BLOCKED forever with a dead service in the table.
            if let Some(existing) = supervisor.get("user-database").cloned() {
                let exited = {
                    let mut proc = existing.lock().unwrap();
                    matches!(proc.child.try_wait(), Ok(Some(_)))
                };
                if exited {
                    supervisor.remove("user-database");
                    supervisor_log(state, "[supervisor] user database exited — restarting it");
                } else {
                    return;
                }
            }
            match supervisor::launch_user_db() {
                Ok(child) => {
                    let pid = child.id();
                    supervisor.insert(
                        "user-database".to_string(),
                        Arc::new(Mutex::new(supervisor::ManagedProcess {
                            child,
                            terminal_window: None,
                            terminal_pidfile: None,
                        })),
                    );
                    supervisor_log(state, format!("[supervisor] launched user database (pid {})", pid));
                }
                Err(e) => supervisor_log(state, format!("[supervisor] user database launch failed: {}", e)),
            }
        }
    }
}

/// The queries the engine client should poll, given the windows currently open
/// (embedded leaves plus detached pop-outs). The light status queries
/// (`module_list`, `profile_list`, `db_status`, `stream_live`) always run; the
/// heavier timeline aggregate (`stats`) runs only while a view that renders it
/// is mounted, and the per-window queries (`userdb_list_users`,
/// `stream_leaderboard`, `stream_schedule`, `audit_list`) only while their
/// window is on screen, so idle windows cost nothing.
fn poll_set_for(state: &AppState) -> Vec<(String, String)> {
    use crate::bsp::ViewType;
    let mut show_top_users = false;
    let mut show_user_admin = false;
    let mut show_stream = false;
    let mut show_audit = false;
    let mut show_metrics = false;
    let mut show_stats = false;
    for (_name, view, _rect, _focused) in state.tree.leaves() {
        match view {
            ViewType::TopUsers => show_top_users = true,
            ViewType::UserManagement => show_user_admin = true,
            ViewType::StreamManager => show_stream = true,
            ViewType::Audit => show_audit = true,
            ViewType::Metrics => show_metrics = true,
            ViewType::EngineGraph | ViewType::ModuleManager | ViewType::CockatielInfo => {
                show_stats = true;
            }
            _ => {}
        }
    }
    // A detached pop-out is a second surface of the same view, so it counts as
    // open too.
    for id in &state.popped_out {
        match id.as_str() {
            "users" => show_top_users = true,
            "user_management" => show_user_admin = true,
            "stream_manager" => show_stream = true,
            "audit" => show_audit = true,
            "metrics" => show_metrics = true,
            "modules" | "chart" | "logo" => show_stats = true,
            _ => {}
        }
    }
    // The stats request is sized to the mounted chart pane: its inner width
    // drives how many buckets are worth returning. With no chart on screen the
    // engine still gets a sane default so nothing changes shape.
    let mut chart_columns: Option<u32> = None;
    let mut metrics_columns: Option<u32> = None;
    for (_name, view, rect, _focused) in state.tree.leaves() {
        match view {
            ViewType::EngineGraph => {
                chart_columns = Some(rect.width.saturating_sub(6).clamp(20, 1000) as u32);
            }
            ViewType::Metrics => {
                metrics_columns = Some(rect.width.saturating_sub(6).clamp(20, 1000) as u32);
            }
            _ => {}
        }
    }
    let columns = chart_columns.unwrap_or(240);
    let mut set: Vec<(String, String)> = crate::db::core_queries(state.stats.chart_time, columns)
        .into_iter()
        .filter(|(k, _)| show_stats || *k != "stats")
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    for (k, v) in crate::db::extended_queries(
        show_top_users,
        show_user_admin,
        show_stream,
        show_audit,
        state.audit_limit,
    ) {
        set.push((k.to_string(), v));
    }
    // The metrics series is only fetched while a surface that draws it is
    // mounted: the chart pane in metrics mode, or the dedicated metrics viewer.
    // `metrics_refresh` is folded into the payload so `r` re-fires the query
    // even when the selection/window are unchanged (the poll set is diffed).
    let metrics_surface = show_metrics || (state.stats.metrics_mode && chart_columns.is_some());
    if metrics_surface {
        // Only fetch the metric list while a surface that uses it is mounted
        // (avoids a full stats-table scan every poll otherwise).
        set.push(("stats_metrics".to_string(), "SELECT 1".to_string()));
        if let Some(metric) = state.stats.selected_metric() {
            let source = state.stats.metric_source_for(metric);
            let buckets = metrics_columns.or(chart_columns).unwrap_or(columns);
            let (k, v) = crate::db::metrics_chart_query(
                &metric.metric,
                &source,
                state.stats.metrics_window.window_secs(),
                buckets,
                state.stats.metrics_refresh,
            );
            set.push((k.to_string(), v));
        }
    }
    if state.tree.any_window(|w| w.wants_remote_nodes_poll()) {
        set.push(("node_list".to_string(), "SELECT 1".to_string()));
    }
    set
}

/// Every root the launcher crawls for module manifests, in the same order as
/// startup: the launch cwd, its sibling `modules/`, then the resolved
/// configured modules directory (installed layout / legacy / `--modules-dir`).
fn plugin_discovery_roots() -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut roots = vec![cwd.clone()];
    if let Some(parent) = cwd.parent() {
        let modules_dir = parent.join("modules");
        if modules_dir.exists() {
            roots.push(modules_dir);
        }
    }
    let modules_dir = crate::supervisor::modules_dir();
    if modules_dir.exists() {
        roots.push(modules_dir);
    }
    roots
}

/// Discover every module across [`plugin_discovery_roots`], de-duplicated by
/// manifest name (the roots overlap: the repo's `modules/` is often inside the
/// cwd as well as being the configured modules dir).
fn discover_all_plugins() -> Vec<crate::plugins::Plugin> {
    let mut discovered: Vec<crate::plugins::Plugin> = Vec::new();
    for root in plugin_discovery_roots() {
        for p in crate::plugins::discover_plugins(&root) {
            if !discovered.iter().any(|x| x.manifest.name == p.manifest.name) {
                discovered.push(p);
            }
        }
    }
    discovered.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    discovered
}

/// `module_rescan_secs` → a ticker period. `0` (or no config) disables the
/// periodic rescan entirely.
fn module_rescan_interval(secs: u32) -> Option<Duration> {
    if secs == 0 {
        None
    } else {
        Some(Duration::from_secs(secs as u64))
    }
}

/// A module is "running" for merge purposes while its process exists OR it is
/// mid-launch/restart. Its plugin entry must survive a lost folder so the
/// process can keep running and the crash ladder can still find it.
fn module_is_active(state: &AppState, name: &str) -> bool {
    let runs = state.module_runs.lock().unwrap();
    matches!(
        runs.get(name).map(String::as_str),
        Some("building" | "starting" | "connected" | "restarting")
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    state: &mut AppState,
    ws_event_rx: &mut mpsc::UnboundedReceiver<WsEvent>,
    ws_command_tx: mpsc::UnboundedSender<WsCommand>,
    ws_broadcast_tx: broadcast::Sender<WsEvent>,
    ws_addr: std::net::SocketAddr,
    ws_auth_token: String,
    supervisor: &mut supervisor::ProcessTable,
    mut plugins: Vec<crate::plugins::Plugin>,
    port: u16,
    mut rebuild_rx: mpsc::UnboundedReceiver<String>,
    mut restart_rx: mpsc::UnboundedReceiver<String>,
    mut retry_rx: mpsc::UnboundedReceiver<(String, supervisor::LaunchMode)>,
    mut launch_rx: mpsc::UnboundedReceiver<(String, Result<(String, Vec<String>), String>)>,
    manage_user_db: bool,
    module_rescan_secs: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    // Input events arrive instantly from a background crossterm reader thread.
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AppEvent>();
    event::spawn_event_reader(event_tx);

    // Periodic module rescan. Discovery runs on a blocking worker so a slow or
    // network-mounted modules tree never stalls input/render; the result comes
    // back through this channel for the main loop to merge. The sender is kept
    // alive even when disabled so `recv()` pends instead of spinning.
    let (rescan_tx, mut rescan_rx) =
        mpsc::unbounded_channel::<Vec<crate::plugins::Plugin>>();
    if let Some(interval) = module_rescan_interval(module_rescan_secs) {
        let tx = rescan_tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                match tokio::task::spawn_blocking(discover_all_plugins).await {
                    Ok(found) => {
                        if tx.send(found).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    }
    let _rescan_tx_keepalive = rescan_tx;

    // User-database provisioning runs in the background so a first-time build
    // never freezes the UI; the engine shows BLOCKED until the service is up.
    // The keepalive sender stays alive for the whole loop so `recv()` pends
    // (rather than returning None forever and spinning the select) when this is
    // a detached window that does not own the stack.
    let (user_db_tx, mut user_db_rx) = mpsc::unbounded_channel::<UserDbProvision>();
    let _user_db_tx_keepalive = user_db_tx.clone();
    if manage_user_db {
        tokio::spawn(async move {
            provision_user_db(user_db_tx).await;
        });
    }

    // Fingerprint of the last drawn frame's shape; a change forces a full
    // repaint instead of a diff. `None` until the first frame is drawn.
    let mut last_shape: Option<crate::app::ScreenShape> = None;
    // Throttle for the detached-window shared-snapshot broadcast.
    let mut last_snapshot_push = Instant::now();

    // External SIGTERM/SIGINT (e.g. `kill`): quit through the normal path so
    // main() runs the full supervisor + terminal teardown (graceful group
    // TERM→KILL of the engine/user-db → WAL flush, disable_raw_mode,
    // LeaveAlternateScreen). Ctrl+C never reaches this handler while raw mode
    // is on (ISIG is off — crossterm delivers it as an ignored key event), so
    // copy/paste behavior is unchanged.
    let (signal_quit_tx, mut signal_quit_rx) = mpsc::unbounded_channel::<()>();
    spawn_signal_quit_task(signal_quit_tx);

    // Wall-clock epoch for the blink phase. The phase is derived from elapsed
    // time in 100ms units instead of a counter advanced on a fixed 100ms
    // ticker, so the draw loop can sleep until the NEXT time something
    // time-driven is actually due (a blink phase flip, the watchdog, an RSS
    // refresh, an expiring prompt) rather than waking every 100ms to build a
    // frame that hasn't changed. `pause_flash_on` / `prompt_flash_on` stay
    // pure functions of the tick value, so the phase is always correct at
    // whatever wall-clock time we happen to draw.
    let tick_epoch = Instant::now();

    // RSS sampling cadence. One `ps` scan every 2s; `None` makes the first
    // wake sample immediately rather than waiting two seconds for the column
    // to populate.
    let mut last_rss_sample: Option<Instant> = None;

    // Autostart: fires ONCE on the first engine connect, launching autostart-tagged
    // modules (the `A` marker) and resuming the paused pipeline. A reconnect
    // does not re-fire it.
    let mut auto_start_done = false;

    // Unresponsive watchdog cadence (only runs when no input is pending).
    let mut watchdog_last = Instant::now();
    // Modules observed looking-dead once; they must look dead on TWO consecutive
    // cycles (1s apart) before the watchdog restarts them, so a transient
    // liveness blip can't kill a healthy module.
    let mut watchdog_suspects: std::collections::HashMap<String, ()> =
        std::collections::HashMap::new();
    // Last poll set pushed to the engine client; the tick arm recomputes it
    // from the open windows and sends an update only when it changes.
    let mut last_poll_set: Vec<(String, String)> = Vec::new();

    loop {
        // How long to sleep until the next time-driven work is due. Input/WS/
        // log-wake events still interrupt the sleep; this is only the floor for
        // the periodic housekeeping (blink phase flip, watchdog, RSS, prompt
        // expiry). When nothing is due soon the loop blocks on events alone.
        let wake_in = {
            let now = Instant::now();
            let tick = elapsed_tick(tick_epoch, now);
            next_redraw_delay_ms(
                state,
                now,
                tick,
                last_rss_sample,
                watchdog_last,
                last_snapshot_push,
            )
        };
        tokio::select! {
            _ = signal_quit_rx.recv() => {
                // SIGTERM/SIGINT received — return so main() runs the normal
                // teardown (supervisor group-kill + terminal restore).
                return Ok(());
            }
            maybe = event_rx.recv() => {
                if let Some(ev) = maybe {
                    if handle_input_event(
                        ev,
                        terminal,
                        state,
                        supervisor,
                        &mut plugins,
                        port,
                        &ws_command_tx,
                        ws_addr,
                        &ws_auth_token,
                    ).await? {
                        return Ok(());
                    }
                }
            }
            maybe_ws = ws_event_rx.recv() => {
                if let Some(ev) = maybe_ws {
                    // Autostart candidates (the `A` marker) are handled once
                    // per TUI session; the guard is `done`, not a setting.
                    handle_ws_event(ev, state, &ws_command_tx, &ws_broadcast_tx);
                    while let Ok(ev) = ws_event_rx.try_recv() {
                        handle_ws_event(ev, state, &ws_command_tx, &ws_broadcast_tx);
                    }
                    // Autostart waits for the first complete `module_list`
                    // snapshot so it can respect `config_complete`: launching
                    // before the engine has answered would start a module
                    // whose required credentials are still missing. The
                    // snapshot is also valid when empty (nothing configured),
                    // where it still resumes the pipeline.
                    if !auto_start_done && state.connected && state.stats.module_list_seen {
                        auto_start_done = true;
                        // Once per session, in the embedded TUI only: the
                        // support note rides the first connect alongside
                        // autostart, and a dismissed note never reopens.
                        state.maybe_open_support_popup_on_connect(true);
                        auto_start_once(
                            state,
                            &plugins,
                            &ws_command_tx,
                        ).await;
                    }
                }
            }
            maybe_rebuild = rebuild_rx.recv() => {
                if let Some(name) = maybe_rebuild {
                    handle_startup_crash(state, &name, supervisor, &plugins, &ws_command_tx).await;
                }
            }
            maybe_restart = restart_rx.recv() => {
                if let Some(name) = maybe_restart {
                    handle_crash(
                        state,
                        &name,
                        supervisor,
                    )
                    .await;
                }
            }
            maybe_retry = retry_rx.recv() => {
                // A crash-ladder backoff elapsed: relaunch the module. Skip if
                // the operator changed its state meanwhile (stopped it, or
                // manually started it — the manual start transitioned the
                // status to "building"/"starting", so this fires and no-ops).
                if let Some((name, _)) = maybe_retry {
                    let still_pending = {
                        let runs = state.module_runs.lock().unwrap();
                        runs.get(&name).map(|s| s.as_str()) == Some("restarting")
                    };
                    if still_pending {
                        supervisor_log(state, format!("[supervisor] relaunching {} after crash backoff", name));
                        request_launch(state, &name, &plugins, &ws_command_tx, false);
                    }
                }
            }
            maybe_launch = launch_rx.recv() => {
                if let Some((name, result)) = maybe_launch {
                    handle_launch_result(
                        state,
                        &name,
                        result,
                        supervisor,
                        &plugins,
                        &ws_command_tx,
                    )
                    .await;
                }
            }
            maybe_user_db = user_db_rx.recv() => {
                if let Some(ev) = maybe_user_db {
                    handle_user_db_provision(ev, state, supervisor);
                }
            }
            maybe_rescan = rescan_rx.recv() => {
                if let Some(found) = maybe_rescan {
                    let report = crate::plugins::merge_plugins(
                        &mut plugins,
                        found,
                        |name| supervisor.contains_key(name) || module_is_active(state, name),
                    );
                    if !report.is_empty() {
                        for name in &report.added {
                            if let Some(plugin) = plugins.iter().find(|p| p.manifest.name == *name) {
                                let position = plugin.manifest.capabilities.clone();
                                crate::supervisor::register_module_approved(name, &position, 100);
                                crate::supervisor::add_to_ordering(name, &position, 100);
                                supervisor_log(
                                    state,
                                    format!("[supervisor] discovered new module '{}' — registered", name),
                                );
                            }
                        }
                        for name in &report.updated {
                            supervisor_log(
                                state,
                                format!("[supervisor] module '{}' metadata changed — refreshed", name),
                            );
                        }
                        for name in &report.removed {
                            supervisor_log(
                                state,
                                format!("[supervisor] module '{}' is no longer on disk — removed from launcher list", name),
                            );
                        }
                    }
                }
            }
            _ = crate::app::log_wake().notified() => {
                // New log lines arrived; fall through to drain + draw below.
            }
            _ = tokio::time::sleep(Duration::from_millis(wake_in)) => {
                // A confirmed credential save is acted on here, on the periodic
                // wake, not only when an input event happens to arrive.
                apply_confirmed_launch(
                    state,
                    &plugins,
                    &ws_command_tx,
                );
                // Refresh the RAM column at most once every two seconds. The
                // sample is one `ps` call for the whole supervisor; the map is
                // copied onto the stats just before drawing (see below).
                let now = Instant::now();
                if last_rss_sample
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(2))
                {
                    let sample = supervisor::sample_process_rss(supervisor);
                    *state.module_ram.lock().unwrap_or_else(|e| e.into_inner()) = sample;
                    last_rss_sample = Some(now);
                }
                // Keep the engine poll set in step with the open views: the
                // heavy per-window queries only run while their window is on
                // screen. Sent only on change (cheap).
                let desired_poll_set = poll_set_for(state);
                if desired_poll_set != last_poll_set {
                    last_poll_set = desired_poll_set.clone();
                    let _ = ws_command_tx.send(WsCommand::SetPollSet(desired_poll_set));
                }
                // A shutdown request the engine never answered must not leave
                // the removal half-done (asked, never resolved, and the engine
                // still there). A broken socket usually shows up as a
                // `Disconnected` instead, which finishes the removal itself —
                // this is the belt to that braces, and it is checked BEFORE the
                // watchdog's `connected` gate because that gate `continue`s
                // exactly when the engine is gone.
                if removal_deadline_passed(state.pending_engine_removal, Instant::now()) {
                    finish_engine_removal(
                        state,
                        &ws_command_tx,
                        EngineRemovalOutcome::Denied(format!(
                            "no answer within {}s",
                            ENGINE_SHUTDOWN_TIMEOUT.as_secs()
                        )),
                    );
                }
                // Watchdog: recover locally-launched modules that the engine
                // flagged unresponsive (hung, but the process may still be
                // alive) or that dropped off the live-session list. Two-strike rule + engine
                // connectivity gate: a transient liveness blip or a stale
                // module_list snapshot (engine disconnected / poll hiccup) must
                // never kill a healthy module.
                if watchdog_last.elapsed() >= Duration::from_secs(1) {
                    watchdog_last = Instant::now();
                    if !state.connected {
                        watchdog_suspects.clear();
                        continue;
                    }
                    let mut looks_dead: Vec<String> = Vec::new();
                    {
                        let runs = state.module_runs.lock().unwrap();
                        for (name, status) in runs.iter() {
                            if status.as_str() != "connected" || !supervisor.contains_key(name) {
                                continue;
                            }
                            let entry = state
                                .stats
                                .module_entries
                                .iter()
                                .find(|e| &e.name == name);
                            match entry {
                                Some(e) if !e.alive || e.status != "connected" => {
                                    looks_dead.push(name.clone());
                                }
                                _ => {
                                    watchdog_suspects.remove(name);
                                }
                            }
                        }
                    }
                    let dead: Vec<String> = looks_dead
                        .into_iter()
                        .filter(|name| {
                            if watchdog_suspects.insert(name.clone(), ()).is_some() {
                                supervisor_log(state, format!("[supervisor] {} looks dead — confirming next cycle", name));
                                false
                            } else {
                                true
                            }
                        })
                        .collect();
                    for name in dead {
                        watchdog_suspects.remove(&name);
                        supervisor_log(state, format!("[supervisor] {} unresponsive — restarting", name));
                        handle_crash(state, &name, supervisor).await;
                    }
                }
            }
        }

        // Auto-deny any prompts that the user never answered before their timeout.
        {
            let mut expired_ids: Vec<String> = Vec::new();
            for pending in &state.pending_prompt {
                if Instant::now() >= pending.deadline {
                    expired_ids.push(pending.prompt.prompt_id_uuid7.clone());
                }
            }
            for prompt_id in expired_ids {
                // Expired credential-session prompts cancel the whole session
                // (nothing is sent to the engine for these).
                if prompt_is_credential(state, &prompt_id) {
                    cancel_credential_session(state);
                    supervisor_log(state, "[supervisor] credential entry timed out — module was not launched");
                    continue;
                }
                // TUI-local prompts (e.g. "disable autostart?") just expire.
                // A share-settings prompt expiring counts as "no" so the
                // queued node_add_modules still gets sent (without sharing).
                if prompt_is_local(&prompt_id) {
                    resolve_share_settings_prompt(state, &prompt_id, false, &ws_command_tx);
                    state.pending_prompt.retain(|p| p.prompt.prompt_id_uuid7 != prompt_id);
                    continue;
                }
                let _ = ws_command_tx.send(WsCommand::SendPromptResponse {
                    prompt_id: prompt_id.clone(),
                    accepted: false,
                    reason: String::new(),
                    values: HashMap::new(),
                });
                state.pending_prompt.retain(|p| p.prompt.prompt_id_uuid7 != prompt_id);
            }
            if state.pending_prompt.is_empty() {
                state.selected_prompt = 0;
            } else {
                state.selected_prompt = state.selected_prompt.min(state.pending_prompt.len() - 1);
            }
        }

        // Drain lines captured from module stdout/stderr into the log window.
        {
            let mut drained: Vec<crate::windows::log::LogEntry> = {
                let mut shared = state.module_logs.lock().unwrap();
                shared.drain(..).collect()
            };
            // Supervisor messages (start/stop/build/crash) go to the log window.
            if let Some(q) = crate::app::SUPERVISOR_LOGS.get() {
                drained.extend(q.lock().unwrap().drain(..));
            }
            if !drained.is_empty() {
                // Push into the SHARED log buffer directly, not through a
                // mounted log window: with no log pane mounted the lines must
                // still be retained (and every log pane renders the same set).
                for entry in drained {
                    crate::app::push_log_global(entry);
                }
            }
        }

        // Overlay supervisor-side module lifecycle statuses (starting/connected/
        // crashed/stopped) over the engine-reported statuses before rendering.
        {
            let runs = state.module_runs.lock().unwrap();
            let mut stale: Vec<String> = Vec::new();
            for entry in &mut state.stats.module_entries {
                let Some(rs) = runs.get(&entry.name) else {
                    continue;
                };
                match rs.as_str() {
                    // Supervisor-owned states the engine can't express.
                    "starting" | "stopped" => entry.status = rs.clone(),
                    // Start failure: only show if the engine isn't already
                    // reporting a failure state.
                    "crashed" => {
                        if entry.status != "crashed" && entry.status != "disconnected" {
                            entry.status = rs.clone();
                        }
                    }
                    // Once connected, trust the engine's fresher status; drop
                    // our flag if the engine reports the module down.
                    "connected" => {
                        if entry.status != "connected" {
                            stale.push(entry.name.clone());
                        }
                    }
                    _ => {}
                }
            }
            drop(runs);
            if !stale.is_empty() {
                let mut runs = state.module_runs.lock().unwrap();
                for name in stale {
                    runs.remove(&name);
                }
            }
        }

        // Startup-deadline overlay: a module stuck in "starting" past the generous
        // window — the engine never reported it connected — is surfaced as a
        // terminal "startup failed" with the last error line as the reason,
        // instead of an eternal spinner. DISPLAY ONLY: the process is left
        // running, so a module that eventually connects still clears it.
        {
            let started = state.module_started_at.lock().unwrap();
            let errors = state.module_last_error.lock().unwrap();
            for entry in &mut state.stats.module_entries {
                if entry.status != "starting" {
                    continue;
                }
                let reason = errors.get(&entry.name).map(String::as_str).unwrap_or("");
                let at = started.get(&entry.name).copied();
                if let Some(failed) = startup_failed_status(at, reason) {
                    entry.status = failed;
                }
            }
        }

        // Error overlay: a still-connected module that recently emitted an
        // error line shows "error" instead of "connected". The module keeps
        // running; it only clears once it stops erroring for a while.
        {
            let errors = state.module_errors.lock().unwrap();
            if !errors.is_empty() {
                let now = Instant::now();
                for entry in &mut state.stats.module_entries {
                    if entry.status == "connected" {
                        if let Some(at) = errors.get(&entry.name) {
                            if now.duration_since(*at) < Duration::from_secs(20) {
                                entry.status = "error".to_string();
                            }
                        }
                    }
                }
            }
        }

        // Publish + forward the shared snapshot for detached pop-out windows so
        // they mirror this TUI's logs + module statuses. Only when a pop-out
        // exists (zero cost otherwise); throttled so a log flood cannot turn
        // every frame into a full-state serialization.
        if !state.popped_out.is_empty()
            && last_snapshot_push.elapsed() >= Duration::from_millis(400)
        {
            last_snapshot_push = Instant::now();
            let snap = crate::app::SharedSnapshot {
                logs: crate::app::log_snapshot(),
                module_status: state
                    .stats
                    .module_entries
                    .iter()
                    .map(|e| (e.name.clone(), e.status.clone()))
                    .collect(),
                connected: state.connected,
                engine_status: state.stats.engine_status.clone(),
            };
            *crate::app::shared_snapshot().lock().unwrap() = snap.clone();
            if let Ok(json) = serde_json::to_string(&snap) {
                let _ = ws_broadcast_tx.send(WsEvent::Snapshot(json));
            }
        }

        // A window that moved or resized can leave stale cells behind, because
        // ratatui only repaints what differs from the previous frame. When the
        // screen's SHAPE changes -- a layout drag, entering/leaving the config
        // editor, a resize -- clear the terminal first so the frame is a full
        // repaint. A focus change is NOT a shape change (it flips one border
        // color and ratatui's diff repaints exactly those cells), so tabbing
        // between panes never flashes. `force_full_redraw` is the manual Ctrl+L
        // escape hatch for any glitch this does not anticipate.
        // The renderers read RAM from `stats`, not from the sampled map, so
        // copy it across on every repaint (cheap: one small map clone).
        crate::app::apply_module_ram(state);
        let terminal_size = terminal.size()?;
        let (term_w, term_h) = (terminal_size.width, terminal_size.height);
        let shape = state.screen_shape(term_w, term_h);
        if state.needs_full_repaint(shape, last_shape) {
            let _ = terminal.clear();
            state.force_full_redraw = false;
        }
        last_shape = Some(shape);

        // Publish the blink phase derived from wall-clock so the PAUSED /
        // waiting-row / prompt markers render the correct phase for this frame.
        state.stats.pause_flash_tick = elapsed_tick(tick_epoch, Instant::now());

        terminal.draw(|frame| {
            let size = frame.area();
            // The configured app background paints every cell first (a
            // `Color::Reset` background leaves the terminal's own background
            // untouched), so windows and the status bar render on top of it.
            frame
                .buffer_mut()
                .set_style(size, Style::default().bg(state.colors.background));
            // The BSP tree owns the main area; the one-row status bar sits at
            // the bottom, outside the tree.
            let main_area = Rect {
                x: size.x,
                y: size.y,
                width: size.width,
                height: size.height.saturating_sub(1),
            };
            let status_bar = Rect {
                x: size.x,
                y: size.y + main_area.height,
                width: size.width,
                height: size.height.saturating_sub(main_area.height),
            };
            // Detached pop-out windows run the same render loop over a single
            // window; give it the FULL main area (the one-row status bar stays
            // at the bottom) instead of its embedded layout sub-rect.
            let single = state.tree.leaf_order().len() == 1;

            // Render every leaf of the BSP tree into its computed rect.
            state.render_windows(frame, main_area, single);

            // Status bar
            let conn_status = if state.connected { "connected" } else { "disconnected" };
            let conn_color = if state.connected { Color::Green } else { Color::Red };
            let border_color = state.colors.active_border_color(state.active_window.title());

            let status_hotkeys = state.hotkeys.format_global();
            let mut status_spans = vec![
                // Bottom-left "layouts" button (click target: layouts_button_rect).
                Span::styled(
                    " layouts ",
                    Style::default().fg(Color::Black).bg(Color::Cyan),
                ),
                Span::styled(
                    format!(" {} ", state.active_window.title()),
                    Style::default().fg(Color::Black).bg(border_color),
                ),
                Span::styled(
                    format!(" {} ", conn_status),
                    Style::default().fg(conn_color),
                ),
            ];
            // Module-load state is only meaningful while the engine link is up;
            // without it the loading counter is just stale noise.
            if state.connected {
                if state.stats.modules_ever_ready {
                    status_spans.push(Span::styled(
                        " modules ready ",
                        Style::default().fg(Color::DarkGray),
                    ));
                } else {
                    status_spans.push(Span::styled(
                        format!(
                            " loading modules {}/{} ",
                            state.stats.modules_live, state.stats.modules_configured
                        ),
                        Style::default().fg(Color::Yellow),
                    ));
                }
            }
            status_spans.push(Span::styled(
                format!("  {}", status_hotkeys),
                Style::default().fg(Color::DarkGray).bg(Color::Black),
            ));
            let status_line = Line::from(status_spans);
            let status_para = Paragraph::new(status_line);
            status_para.render(status_bar, frame.buffer_mut());

            })?;
    }
}

/// On SIGTERM/SIGINT (an external `kill`), nudge the event loop to quit so
/// main() runs the full supervisor + terminal teardown — the same restore the
/// double-Esc quit path uses. The terminal is NOT restored here: restoring
/// first and then letting the loop draw once more would scribble ratatui
/// escape codes onto the restored terminal; the teardown in main() does the
/// restore immediately after run_app returns.
fn spawn_signal_quit_task(signal_quit_tx: mpsc::UnboundedSender<()>) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
            let mut sigint = signal(SignalKind::interrupt()).expect("install SIGINT handler");
            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
            let _ = signal_quit_tx.send(());
        }
        #[cfg(not(unix))]
        {
            // No POSIX signals here — hold the sender so the loop's recv()
            // never sees a closed channel.
            let _ = signal_quit_tx;
            std::future::pending::<()>().await;
        }
    });
}

/// Handle an engine (WebSocket) event. Broadcasts to sub-windows, updates the
/// log/stats/prompt state.
fn handle_ws_event(
    event: WsEvent,
    state: &mut AppState,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    ws_broadcast_tx: &broadcast::Sender<WsEvent>,
) {
    // Once the TUI has forgotten its engine, NOTHING from the old connection
    // may change anything — not the log (it would keep growing from a dead
    // engine), not a stats update (a whole `GlobalStats` arrives and would
    // replace the cleared one wholesale), and not a late `Disconnected` (which
    // would put a connection back on the engine row). The switch is raised
    // AFTER the shutdown answer is read, so the answer itself still gets here.
    if state.engine_forgotten() {
        return;
    }
    let _ = ws_broadcast_tx.send(event.clone());
    match event {
        WsEvent::Connected => {
            state.connected = true;
            state.stats.engine_status = "connected".to_string();
            // Build identity is fixed for a connection, so it is a one-shot
            // read rather than part of the 2s poll. Fired after the
            // forgotten-engine early return above, so a removed engine is
            // never asked anything.
            let _ = ws_command_tx.send(WsCommand::SendQuery {
                query_id: "engine_info".to_string(),
                sql: "SELECT 1".to_string(),
            });
        }
        WsEvent::Disconnected => {
            // A shutdown request the engine never answered: its socket went
            // first. Finish the removal rather than leaving it half-done with
            // nothing left to finish it.
            if state.pending_engine_removal.take().is_some() {
                finish_engine_removal(
                    state,
                    ws_command_tx,
                    EngineRemovalOutcome::Denied(
                        "the connection closed before the engine answered".to_string(),
                    ),
                );
                return;
            }
            state.connected = false;
            state.stats.engine_status = "disconnected".to_string();
            // Engine prompts are only answerable while the engine link is up.
            // Drop the credential session (its prompts are tied to the same
            // save round-trip) and every non-local prompt, while leaving the
            // TUI-local confirmations (e.g. "disable autostart?") intact —
            // those are resolved by the TUI and never sent to the engine.
            let before = state.pending_prompt.len();
            if state.credential_session.is_some() {
                cancel_credential_session(state);
            }
            state
                .pending_prompt
                .retain(|p| prompt_is_local(&p.prompt.prompt_id_uuid7));
            let removed = before.saturating_sub(state.pending_prompt.len());
            if state.pending_prompt.is_empty() {
                state.selected_prompt = 0;
            } else {
                state.selected_prompt = state
                    .selected_prompt
                    .min(state.pending_prompt.len() - 1);
            }
            if removed > 0 {
                supervisor_log(
                    state,
                    format!(
                        "[supervisor] engine disconnected — cleared {} stale prompt(s)",
                        removed
                    ),
                );
            }
        }
        WsEvent::Log { source, message, event_type } => {
            crate::app::push_log_global(crate::windows::log::LogEntry {
                timestamp: String::new(),
                source,
                message,
                event_type,
            });
        }
        // A DETACHED window mirroring its parent: replace our log buffer with the
        // parent's, overlay its module statuses and adopt its connection state.
        WsEvent::Snapshot(json) => {
            match serde_json::from_str::<crate::app::SharedSnapshot>(&json) {
                Ok(snap) => {
                    crate::app::set_log_global(snap.logs);
                    crate::app::apply_module_status(
                        &mut state.stats.module_entries,
                        &snap.module_status,
                    );
                    // The config on disk is authoritative for row ordering, so
                    // a stale/detached snapshot cannot snap rows back either.
                    supervisor::reorder_module_entries(&mut state.stats);
                    state.connected = snap.connected;
                    state.stats.engine_status = snap.engine_status;
                }
                Err(e) => crate::app::supervisor_log_global(format!(
                    "[ws] bad snapshot from parent: {}",
                    e
                )),
            }
        }
        WsEvent::StatsUpdate(stats) => {
            apply_stats_update_with(state, stats, supervisor::reorder_module_entries);
        }
        WsEvent::ConnectionInfo { ip, port, pin } => {
            state.stats.connection = db::ConnectionInfo { ip, port, pin };
        }
        WsEvent::Prompt(prompt) => {
            let timeout = if prompt.timeout > 0 {
                prompt.timeout as u64
            } else {
                30
            };
            let title = prompt_title(&prompt);
            // Selecting the newest prompt makes an arriving question
            // discoverable, but only when it cannot interrupt typing in the
            // currently selected free-text prompt. Focus itself is never
            // stolen here: a pane the operator is not in stays where it is.
            let keep_typing = state.active_window == WindowId::Prompts
                && state
                    .pending_prompt
                    .get(state.selected_prompt)
                    .map(|p| !p.text_input.is_empty())
                    .unwrap_or(false);
            let (form_values, form_focus) = if prompt.fields.is_empty() {
                (Vec::new(), 0usize)
            } else {
                let values = prompt
                    .fields
                    .iter()
                    .map(|f| {
                        if !f.initial.is_empty() {
                            f.initial.clone()
                        } else if f.kind == PromptFieldKind::PromptFieldBoolean as i32 {
                            "false".to_string()
                        } else {
                            String::new()
                        }
                    })
                    .collect();
                (values, 0usize)
            };
            state.pending_prompt.push_back(crate::app::PendingPrompt {
                deadline: Instant::now() + Duration::from_secs(timeout),
                prompt,
                text_input: String::new(),
                form_values,
                form_focus,
            });
            if !keep_typing {
                state.selected_prompt = state.pending_prompt.len() - 1;
            }
            supervisor_log(state, format!("[supervisor] Action needed: {}", title));
        }
        WsEvent::QueryResult { query_id, result } => {
            // Surface query failures (notably set_credentials) into the log
            // window instead of silently dropping them. On a successful
            // credential save, signal the main loop to launch the module; on
            // failure, clear any pending launch so it never fires.
            if query_id == "set_credentials" {
                if result.success {
                    // The main loop launches `pending_launch` only once this
                    // flag is set, so a failed save never launches the module.
                    state.pending_launch_confirmed = true;
                } else {
                    state.pending_launch = None;
                    state.pending_launch_confirmed = false;
                    let msg = if result.error.is_empty() {
                        "set_credentials failed (no error detail)".to_string()
                    } else {
                        format!("set_credentials failed: {}", result.error)
                    };
                    supervisor_log(state, msg);
                }
            }
            if query_id == "pipeline_set_paused" {
                // The gate's own answer, in the log window: how many messages
                // are being HELD / RELEASED, and whether this press actually
                // moved the gate or was a no-op repeat.
                if let Some(note) = db::pipeline_pause_note(&result) {
                    supervisor_log(state, note);
                }
            }
            if query_id == "db_cleanup" {
                if result.success {
                    let days = serde_json::from_slice::<serde_json::Value>(&result.result_blob)
                        .ok()
                        .and_then(|v| v.get("older_than_days").and_then(|n| n.as_u64()))
                        .unwrap_or(0);
                    supervisor_log(
                        state,
                        format!("[database] stats cleanup complete (older than {} day(s))", days),
                    );
                    // Refresh the target list so the dialog shows the new size.
                    send_engine_query(ws_command_tx, "db_info".to_string(), "SELECT 1".to_string());
                } else {
                    supervisor_log(
                        state,
                        format!(
                            "[database] stats cleanup failed: {}",
                            if result.error.is_empty() { "no error detail" } else { &result.error }
                        ),
                    );
                }
            }
            if query_id == "node_list" {
                if result.success {
                    if let Some(w) = state.get_window_mut(WindowId::Modules) {
                        w.apply_remote_node_list(&result.result_blob);
                    }
                } else {
                    let msg = format!(
                        "node_list failed: {}",
                        if result.error.is_empty() { "no error detail" } else { &result.error }
                    );
                    if let Some(w) = state.get_window_mut(WindowId::Modules) {
                        w.set_remote_node_status(msg, true);
                    }
                }
            }
            if query_id.starts_with("node_") && query_id != "node_list" {
                let (msg, error) = node_control_feedback(&query_id, &result);
                if let Some(w) = state.get_window_mut(WindowId::Modules) {
                    if query_id == "node_connect" && result.success {
                        w.apply_node_connect_result(&result.result_blob);
                    }
                    w.set_remote_node_status(msg.clone(), error);
                }
                supervisor_log(state, format!("[nodes] {msg}"));
            }
            // The engine's answer to "shut down" — the second step of removing
            // it, and the only step that can finish the removal. The request is
            // cleared first so a duplicate/late answer cannot run it twice.
            if query_id == ENGINE_SHUTDOWN_QUERY && state.pending_engine_removal.take().is_some() {
                let outcome = classify_engine_shutdown(&result);
                finish_engine_removal(state, ws_command_tx, outcome);
            }
        }
    }
}

/// Handle a single input event (key / mouse / resize). Returns true when the
/// app should quit.
#[allow(clippy::too_many_arguments)]
async fn handle_input_event(
    ev: AppEvent,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    state: &mut AppState,
    supervisor: &mut supervisor::ProcessTable,
    plugins: &mut Vec<crate::plugins::Plugin>,
    port: u16,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    ws_addr: std::net::SocketAddr,
    ws_auth_token: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    match ev {
        AppEvent::Key(key) => {
            // The autostart support pop-up is modal: while it is open every
            // key belongs to it (Down/Enter continue, Esc dismisses).
            if state.support_popup_key(key) {
                return Ok(false);
            }
            // The "shut down the engine as well?" quit prompt is modal.
            if state.quit_prompt_open {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        state.keep_engine_on_exit = false;
                        return Ok(true);
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') => {
                        state.keep_engine_on_exit = true;
                        return Ok(true);
                    }
                    KeyCode::Esc => {
                        state.quit_prompt_open = false;
                        state.force_full_redraw = true;
                    }
                    _ => {}
                }
                return Ok(false);
            }
            // A window in config-editor mode consumes every key.
            let hotkeys = state.hotkeys.clone();
            if let Some(window) = state.get_window_mut(state.active_window) {
                if window.in_editor() {
                    if window.editor_key(key, &hotkeys) {
                        // Both post-save answers are read INSIDE the window
                        // borrow and logged outside it: the log needs
                        // `&AppState` while the window holds `&mut`, and the
                        // module warning's "is it running" check needs
                        // `&AppState.module_runs`.
                        let saved_module = window.take_saved_module();
                        let saved_engine = window.take_saved_engine();
                        if let Some(saved) = saved_module {
                            let running = state
                                .module_runs
                                .lock()
                                .unwrap()
                                .get(&saved)
                                .map(|s| s == "connected" || s == "starting")
                                .unwrap_or(false);
                            if running {
                                supervisor_log(state, format!("[supervisor] {} config saved — restart the module (x) to apply", saved));
                            }
                        }
                        // The engine mirror of the module warning. It is a
                        // LIST rather than a flag because most of what the
                        // editor can change is re-read by the running engine
                        // anyway: only the boot-bound settings need a restart,
                        // and naming them (with the reason) is the point.
                        // The key is named too: pointing at a restart that does
                        // not exist is how a warning becomes wallpaper, and
                        // there is now an action to point at.
                        if let Some(notes) = saved_engine {
                            if notes.is_empty() {
                                supervisor_log(state, "[supervisor] engine config saved — the running engine re-reads every change");
                            } else {
                                let list = notes
                                    .iter()
                                    .map(|n| format!("{} ({})", n.key, n.why))
                                    .collect::<Vec<_>>()
                                    .join("; ");
                                supervisor_log(state, format!(
                                    "[supervisor] engine config saved — restart the engine (Ctrl+R on the engine row) to apply: {}",
                                    list
                                ));
                            }
                        }
                        return Ok(false);
                    }
                }
            }

            // A window in add-module browser mode consumes every key (the
            // browser owns the whole interaction until Esc). Resolve the action
            // inside the window borrow, then dispatch it outside.
            let (in_browser, browser_action) = match state.get_window_mut(state.active_window) {
                Some(w) if w.in_browser() => (true, w.browser_key(key, &hotkeys)),
                _ => (false, None),
            };
            if in_browser {
                // The browser resolves either `AdoptModule` (an action) or
                // `Noop` (a consumed key); nothing else. Dispatch the former.
                if let Some(Action::AdoptModule(dir, mode)) = browser_action {
                    if dispatch_action(
                        state,
                        Action::AdoptModule(dir, mode),
                        supervisor,
                        plugins,
                        port,
                        ws_command_tx,
                        ws_addr,
                        ws_auth_token,
                    )
                    .await?
                    {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }

            // A window with a modal confirmation dialog open consumes every key
            // (like the browser above). Resolve the action inside the window
            // borrow, then dispatch it outside.
            let (in_dialog, dialog_action) = match state.get_window_mut(state.active_window) {
                Some(w) if w.in_dialog() => (true, w.dialog_key_with_hotkeys(key, &hotkeys)),
                _ => (false, None),
            };
            if in_dialog {
                if let Some(action) = dialog_action {
                    if dispatch_action(
                        state,
                        action,
                        supervisor,
                        plugins,
                        port,
                        ws_command_tx,
                        ws_addr,
                        ws_auth_token,
                    )
                    .await?
                    {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }

            // The F1 accessibility help modal: ESC is the safe route out.
            if state.help_open {
                if key.code == KeyCode::Esc {
                    state.close_help();
                }
                return Ok(false);
            }

            // F1 opens the accessibility help modal; Ctrl+u toggles TTS.
            if key.code == KeyCode::F(1) {
                state.open_help();
                return Ok(false);
            }
            // F2 (or clicking the status-bar "layouts" button) opens the layout
            // preset picker.
            if key.code == KeyCode::F(2) {
                state.open_layouts();
                state.force_full_redraw = true;
                return Ok(false);
            }
            // The layouts picker owns the keyboard while it is open.
            if state.layouts_open {
                let n = crate::bsp::preset_names().len();
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        state.layouts_cursor = if state.layouts_cursor == 0 {
                            n.saturating_sub(1)
                        } else {
                            state.layouts_cursor - 1
                        };
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        state.layouts_cursor = (state.layouts_cursor + 1) % n.max(1);
                    }
                    KeyCode::Enter => {
                        let i = state.layouts_cursor;
                        state.close_layouts();
                        if state.apply_layout_preset(i) {
                            persist_layout(state);
                        }
                        state.force_full_redraw = true;
                    }
                    KeyCode::Esc => {
                        state.close_layouts();
                        state.force_full_redraw = true;
                    }
                    _ => {}
                }
                return Ok(false);
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
                let enabled = state.toggle_tts();
                supervisor_log(state, if enabled {
                    "[accessibility] TTS announcements enabled (F1 for help)".to_string()
                } else {
                    "[accessibility] TTS announcements disabled".to_string()
                });
                return Ok(false);
            }

            // The view-type dropdown (per-pane `[v]` menu) owns the keyboard
            // while it is open: arrows/w/s move, confirm swaps the view, deny/esc
            // closes without changing anything.
            if state.dropdown.is_open() {
                match key.code {
                    KeyCode::Up | KeyCode::Char('w') => { state.dropdown.cursor_up(); return Ok(false); }
                    KeyCode::Down | KeyCode::Char('s') => { state.dropdown.cursor_down(); return Ok(false); }
                    KeyCode::Enter | KeyCode::Char('y') => {
                        if state.confirm_dropdown() {
                            state.force_full_redraw = true;
                            persist_layout(state);
                        }
                        return Ok(false);
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Tab => {
                        state.dropdown.close();
                        return Ok(false);
                    }
                    _ => return Ok(false),
                }
            }

            // Ctrl+Alt+arrows resize the focused pane from the keyboard.
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && key.modifiers.contains(KeyModifiers::ALT)
            {
                if let Some(delta) = keyboard_resize_delta(key.code) {
                    if state.tree.resize_focused(delta) {
                        state.force_full_redraw = true;
                        persist_layout(state);
                    }
                }
                return Ok(false);
            }

            // Ctrl+L: force a full repaint on the next frame. The automatic
            // shape-change repaint covers layout/editor/focus transitions, so
            // this is the manual escape hatch for anything it misses.
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
                state.force_full_redraw = true;
                return Ok(false);
            }

            // Prompt link shortcuts work from any focused pane: the selected
            // prompt is the one the prompts window highlights.
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o') {
                open_selected_prompt_link(state);
                return Ok(false);
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('y') {
                copy_selected_prompt_link(state);
                return Ok(false);
            }

            // Prompts are answered in the dedicated prompts window (Tab to
            // focus it). While another window is focused, prompts wait in the
            // queue and the rest of the TUI stays fully navigable. Left/right
            // cycle the queue; y/n (or typed text + Enter) answers the focused
            // prompt.
            if state.active_window == WindowId::Prompts && !state.pending_prompt.is_empty() {
                if handle_prompt_key(state, key, plugins, supervisor, ws_command_tx) {
                    return Ok(false);
                }
            }

            // Double-Esc quits. Ctrl+C is deliberately NOT bound to quit so
            // that copy/paste stays safe; a single Esc just records the time
            // (an Esc consumed by a prompt/form never reaches this point).
            if key.code == KeyCode::Esc {
                let now = Instant::now();
                let double_esc = state
                    .last_esc_press
                    .map(|t| now.duration_since(t) < Duration::from_secs(2))
                    .unwrap_or(false);
                state.last_esc_press = Some(now);
                if double_esc {
                    state.open_quit_prompt();
                    state.force_full_redraw = true;
                    return Ok(false);
                }
            }

            // A global (nav) binding: `q` quits, focus moves are handled in
            // place, and anything else dispatchable (the pipeline pause
            // toggle) goes through the same path a window action takes — a
            // global binding has to work from every focused window.
            if let Some(action) = state.handle_global_key(key) {
                if let Action::Quit = action {
                    state.open_quit_prompt();
                    state.force_full_redraw = true;
                    return Ok(false);
                }
                if is_dispatchable(&action) {
                    if dispatch_action(
                        state,
                        action,
                        supervisor,
                        plugins,
                        port,
                        ws_command_tx,
                        ws_addr,
                        ws_auth_token,
                    )
                    .await?
                    {
                        return Ok(true);
                    }
                    return Ok(false);
                }
            }

            let active_id = state.active_window;
            let window_name = active_id.name().to_string();

            // Ctrl+Shift + the module "start" key → force-rebuild and start the
            // selected module (overrides any prebuilt binary path).
            if is_force_rebuild_start_key(&state.hotkeys, &window_name, key) {
                // Same rule as the plain start key: with the engine row
                // selected there is no module to rebuild and launch.
                if focused_selection_is_module(state) {
                    let name = selected_module_name(state);
                    if !name.is_empty() {
                        request_launch(state, &name, &*plugins, ws_command_tx, true);
                        return Ok(false);
                    }
                }
            }

            // Config-driven window actions (start/stop/del/auto/creds/test/...)
            if let Some(action) = state
                .hotkeys
                .window_action(&window_name, &key)
                .cloned()
            {
                if is_dispatchable(&action) {
                    // A per-module action on a non-module row is refused
                    // loudly. `start`/`stop`/`del`/`auto`/`copy`/`clear`/
                    // `creds`/`test` all resolve to a module name, and the
                    // fallback for "no name here" is the FIRST module, not
                    // nothing — which is how an operator ends up killing a
                    // module they were not looking at.
                    if is_module_scoped(&action) && !focused_selection_is_module(state) {
                        supervisor_log(
                            state,
                            format!(
                                "[supervisor] {} does not apply to the engine — select a module row first",
                                action_label(&action)
                            ),
                        );
                        return Ok(false);
                    }
                    let action = fill_window_action(state, &window_name, action);
                    if dispatch_action(
                        state,
                        action,
                        supervisor,
                        plugins,
                        port,
                        ws_command_tx,
                        ws_addr,
                        ws_auth_token,
                    )
                    .await?
                    {
                        return Ok(true);
                    }
                    return Ok(false);
                }
            }

            let mut stats = std::mem::take(&mut state.stats);
            if let Some(window) = state.get_window_mut(active_id) {
                let action = window.handle_key(key, &mut stats);
                state.stats = stats;
                if let Some(action) = action {
                    if dispatch_action(
                        state,
                        action,
                        supervisor,
                        plugins,
                        port,
                        ws_command_tx,
                        ws_addr,
                        ws_auth_token,
                    )
                    .await?
                    {
                        return Ok(true);
                    }
                }
            } else {
                state.stats = stats;
            }
            Ok(false)
        }
        AppEvent::Paste(text) => {
            // The support pop-up is modal; a paste never reaches a pane.
            if state.support_popup_open {
                return Ok(false);
            }
            // Paste into the active config editor first.
            if let Some(window) = state.get_window_mut(state.active_window) {
                if window.editor_paste(&text) {
                    return Ok(false);
                }
            }
            // Pasting makes sense into a focused free-text prompt (e.g. an API
            // key or stream id). Ignore it everywhere else.
            if state.active_window == WindowId::Prompts && !state.pending_prompt.is_empty() {
                let idx = state.selected_prompt.min(state.pending_prompt.len() - 1);
                if state.pending_prompt[idx].prompt.kind() != PromptKind::Boolean {
                    state.pending_prompt[idx].text_input.push_str(&text);
                }
            }
            Ok(false)
        }
        AppEvent::Mouse(mouse) => {
            // The support pop-up is modal: a left click (anywhere) dismisses
            // it, and every other mouse event is swallowed rather than routed
            // to the panes underneath.
            if state.support_popup_open {
                if matches!(
                    mouse.kind,
                    crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
                ) {
                    state.support_popup_click();
                }
                return Ok(false);
            }
            let size = terminal.size()?;
            let full_area = Rect::new(0, 0, size.width, size.height);

            // The layouts picker is modal while open: a click on a preset applies
            // it, a click anywhere else closes it.
            if state.layouts_open {
                if matches!(
                    mouse.kind,
                    crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
                ) {
                    if let Some(rect) = crate::app::layouts_modal_rect(full_area) {
                        let inside = mouse.column >= rect.x
                            && mouse.column < rect.x.saturating_add(rect.width)
                            && mouse.row > rect.y
                            && mouse.row < rect.y.saturating_add(rect.height).saturating_sub(1);
                        if inside {
                            let idx = (mouse.row - rect.y - 1) as usize;
                            state.close_layouts();
                            if idx < crate::bsp::preset_names().len()
                                && state.apply_layout_preset(idx)
                            {
                                persist_layout(state);
                            }
                        } else {
                            state.close_layouts();
                        }
                        state.force_full_redraw = true;
                    }
                }
                return Ok(false);
            }

            // The bottom-left "layouts" status-bar button opens the picker.
            if matches!(
                mouse.kind,
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
            ) {
                let btn = crate::app::layouts_button_rect(full_area);
                if mouse.column >= btn.x
                    && mouse.column < btn.x.saturating_add(btn.width)
                    && mouse.row == btn.y
                {
                    state.open_layouts();
                    state.force_full_redraw = true;
                    return Ok(false);
                }
            }

            // Dropdown dismissal: a click inside is swallowed (mouse item
            // selection is not implemented yet); a click outside closes it and
            // then continues as an ordinary click.
            if state.dropdown.is_open()
                && matches!(
                    mouse.kind,
                    crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
                )
            {
                if state.dropdown_contains(full_area, mouse.column, mouse.row) {
                    return Ok(false);
                }
                state.dropdown.close();
                state.force_full_redraw = true;
            }

            match mouse.kind {
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                    // Pane-header controls take precedence over every other
                    // click target. In particular a lower child's header row
                    // can also be a divider row, so the button hit-test must
                    // run BEFORE `split_at_point`, the prompt links and the
                    // dropdown: a button cell never starts a drag or opens the
                    // `[v]` menu.
                    if let Some((leaf_id, button)) =
                        state.pane_header_button_under(mouse.column, mouse.row)
                    {
                        state.tree.dragging = None;
                        state.tree.drag_start = None;
                        state.dropdown.close();
                        state.tree.set_focus_to(&leaf_id);
                        state.sync_active_window();
                        state.announce_focus();
                        // Closing the last pane is a no-op; the helper already
                        // omits `[x]` for a single-leaf tree, and this guard
                        // keeps main consistent with it.
                        let can_close = state.tree.leaf_order().len() > 1;
                        if !matches!(button, PaneHeaderButton::Close) || can_close {
                            if let Some(view) = state.tree.view_at(&leaf_id) {
                                let action = button.action(view);
                                if dispatch_action(
                                    state,
                                    action,
                                    supervisor,
                                    plugins,
                                    port,
                                    ws_command_tx,
                                    ws_addr,
                                    ws_auth_token,
                                )
                                .await?
                                {
                                    return Ok(true);
                                }
                            }
                        }
                        state.force_full_redraw = true;
                        return Ok(false);
                    }

                    // Clicking any wrapped row of a prompt's link opens it.
                    // Consume the click after opening so it cannot also move
                    // focus, start a drag or open a pane dropdown.
                    if let Some(url) = state.tree.link_at(mouse.column, mouse.row) {
                        match open::that(&url) {
                            Ok(()) => supervisor_log(
                                state,
                                format!("[prompt] opening setup link: {}", url),
                            ),
                            Err(e) => supervisor_log(
                                state,
                                format!("[prompt] could not open setup link {}: {}", url, e),
                            ),
                        }
                        return Ok(false);
                    }

                    // Resolve the divider FIRST: the header row of the lower
                    // child of a horizontal split IS the divider, so a click
                    // there would otherwise both open the dropdown and start a
                    // drag (the dropdown then closed the TUI via its panic).
                    let divider = state.tree.split_at_point(mouse.column, mouse.row);

                    // Focus-on-click: map click to the leaf whose computed rect contains it.
                    let (leaf_id, is_header) =
                        state.leaf_at_point(mouse.column, mouse.row).unwrap_or_default();

                    if !leaf_id.is_empty() {
                        // Focus this leaf.
                        state.tree.set_focus_to(&leaf_id);
                        state.sync_active_window();
                        state.announce_focus();
                        // Clicking the `[v]` header opens that pane's dropdown,
                        // unless the click is on a divider (see the Up handler).
                        if header_opens_on_press(is_header, divider.is_some()) {
                            if let Some(view) = state.tree.view_at(&leaf_id) {
                                state.dropdown.open(&leaf_id, view);
                                state.force_full_redraw = true;
                            }
                        }
                    }

                    // Start a drag if the click is on ANY divider in the tree — every
                    // sub-window's border is draggable, in both axes.
                    if let Some((path, dir)) = divider {
                        state.tree.dragging = Some((path, dir));
                        state.tree.drag_start = Some((mouse.column, mouse.row));
                    }
                }
                crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                    if state.tree.dragging.is_some() {
                        state.tree.update_split_drag(mouse.column, mouse.row);
                        state.force_full_redraw = true;
                    }
                }
                crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                    // A plain click on a divider row (no movement) should still
                    // open that pane's dropdown. A real drag must not.
                    let release = (mouse.column, mouse.row);
                    let start = state.tree.drag_start;
                    state.tree.dragging = None;
                    state.tree.drag_start = None;
                    let (leaf_id, is_header) =
                        state.leaf_at_point(mouse.column, mouse.row).unwrap_or_default();
                    if header_click_finished(start, release, is_header) && !leaf_id.is_empty() {
                        if let Some(view) = state.tree.view_at(&leaf_id) {
                            state.dropdown.open(&leaf_id, view);
                            state.force_full_redraw = true;
                        }
                    }
                    persist_layout(state);
                }
                _ => {}
            }

            let active_id = state.active_window;
            if let Some(window) = state.get_window_mut(active_id) {
                if let Some(Action::Quit) = window.handle_mouse(mouse, full_area) {
                    state.open_quit_prompt();
                    state.force_full_redraw = true;
                    return Ok(false);
                }
            }
            Ok(false)
        }
        AppEvent::Resize(w, h) => {
            if w > 0 && h > 0 {
                let area = Rect::new(0, 0, w, h);
                let _ = terminal.resize(area);
                // Re-clamp every divider against the new size so a split that
                // was dragged to the edge at the old size cannot leave a pane
                // collapsed (and un-grabbable) at the new one.
                state.tree.renormalize(area);
            }
            Ok(false)
        }
    }
}

/// Handle a keypress for the prompt currently focused in the prompts window.
/// Returns true if the key was consumed by the prompt (so the caller skips
/// normal navigation/actions). Left/right cycle through the queue; y/n or
/// typed text + Enter answers the focused prompt; Esc cancels it.
fn handle_prompt_key(
    state: &mut AppState,
    key: KeyEvent,
    plugins: &[crate::plugins::Plugin],
    supervisor: &mut supervisor::ProcessTable,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) -> bool {
    let len = state.pending_prompt.len();
    if len == 0 {
        return false;
    }
    if state.selected_prompt >= len {
        state.selected_prompt = len - 1;
    }

    // A setup FORM owns Left/Right for SELECT cycling, so it handles its keys
    // before the generic queue cycling below.
    if !state.pending_prompt[state.selected_prompt].prompt.fields.is_empty() {
        return handle_prompt_form_key(state, key, ws_command_tx);
    }

    // Left/right cycle the queue regardless of prompt type.
    if key.code == KeyCode::Left || key.code == KeyCode::Right {
        state.selected_prompt = if key.code == KeyCode::Left {
            (state.selected_prompt + len - 1) % len
        } else {
            (state.selected_prompt + 1) % len
        };
        return true;
    }

    let prompt_id = state.pending_prompt[state.selected_prompt].prompt.prompt_id_uuid7.clone();

    // Boolean prompts answer y/n; string/credential prompts accept typed text
    // (credentials are masked on display, but the plaintext still lives in
    // `text_input` so it can travel in PromptResponse.reason). Prompts that
    // belong to a credential session are collected locally instead of being
    // answered against the engine.
    if state.pending_prompt[state.selected_prompt].prompt.kind() != PromptKind::Boolean {
        match key.code {
            KeyCode::Char(c)
                if key.kind != KeyEventKind::Release
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                state.pending_prompt[state.selected_prompt].text_input.push(c);
                return true;
            }
            KeyCode::Backspace => {
                state.pending_prompt[state.selected_prompt].text_input.pop();
                return true;
            }
            KeyCode::Enter => {
                let reason = state.pending_prompt[state.selected_prompt].text_input.clone();
                if !finish_credential_field(state, &prompt_id, reason.clone(), ws_command_tx) {
                    let _ = ws_command_tx.send(WsCommand::SendPromptResponse {
                        prompt_id,
                        accepted: true,
                        reason,
                        values: HashMap::new(),
                    });
                    remove_prompt_at(state, state.selected_prompt);
                }
                return true;
            }
            KeyCode::Esc => {
                if prompt_is_credential(state, &prompt_id) {
                    cancel_credential_session(state);
                } else {
                    let _ = ws_command_tx.send(WsCommand::SendPromptResponse {
                        prompt_id,
                        accepted: false,
                        reason: String::new(),
                        values: HashMap::new(),
                    });
                    remove_prompt_at(state, state.selected_prompt);
                }
                return true;
            }
            _ => return false,
        }
    }

    // y/n prompt.
    let answer = match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => Some(true),
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(false),
        _ => None,
    };
    if let Some(accepted) = answer {
        if prompt_is_credential(state, &prompt_id) {
            if accepted {
                finish_credential_field(state, &prompt_id, "true".to_string(), ws_command_tx);
            } else {
                cancel_credential_session(state);
            }
        } else if prompt_is_local(&prompt_id) {
            // TUI-local prompts are resolved here (no engine round-trip).
            if resolve_share_settings_prompt(state, &prompt_id, accepted, ws_command_tx) {
                // The final answer (if any) sends `node_add_modules`.
            } else if let Some(mod_name) = prompt_id.strip_prefix("tui-local:disable-autostart:") {
                // "Yes" disables autostart AND stops the crash loop — the
                // module stays dead instead of being relaunched over and over.
                if accepted {
                    set_autostart(plugins, mod_name, false);
                    if let Some(proc) = supervisor.remove(mod_name) {
                        let mut proc = proc.lock().unwrap();
                        supervisor_log(state, format!("[supervisor] Killing {} (pid {}) — crash loop stopped", mod_name, proc.pid()));
                        proc.kill();
                    }
                    state.module_runs.lock().unwrap().insert(mod_name.to_string(), "stopped".to_string());
                    supervisor_log(state, format!("[supervisor] {} disabled: autostart off + stopped (no more relaunches)", mod_name));
                } else {
                    supervisor_log(state, format!("[supervisor] {} left running (crash loop continues)", mod_name));
                }
            } else if let Some(mod_name) = prompt_id.strip_prefix("tui-local:clear-config:") {
                // On "yes" empty the module's `.env` + `config.json` values
                // (keys kept).
                if accepted {
                    if let Some(plugin) = plugins.iter().find(|p| p.manifest.name == mod_name) {
                        match supervisor::clear_module_config_for(&plugin.manifest.name, &plugin.directory) {
                            Ok(()) => supervisor_log(
                                state,
                                format!("[supervisor] cleared all values from {}'s data-dir config (.env + config.json)", mod_name),
                            ),
                            Err(e) => supervisor_log(
                                state,
                                format!("[supervisor] failed to clear {}'s config: {}", mod_name, e),
                            ),
                        }
                    } else {
                        supervisor_log(state, format!("[supervisor] cannot clear {}'s config: module not found", mod_name));
                    }
                }
            } else if let Some(mod_name) = prompt_id.strip_prefix("tui-local:delete-module:") {
                // On "yes" kill + fully unregister the module (process,
                // modules.json, config.json ordering). Mirrors the clear-config
                // confirm flow — deleting is destructive and needs a confirm.
                if accepted {
                    delete_module(state, supervisor, &mod_name);
                }
            } else if prompt_id == "tui-local:remove-engine" {
                if accepted {
                    begin_engine_removal(state, ws_command_tx);
                } else {
                    supervisor_log(state, "[supervisor] remove engine cancelled");
                }
            }
            remove_prompt_at(state, state.selected_prompt);
        } else {
            // Send the literal answer too: some adapters inspect `reason`
            // (e.g. to distinguish an explicit "n" from a timeout), while
            // `accepted` stays the authoritative boolean.
            let _ = ws_command_tx.send(WsCommand::SendPromptResponse {
                prompt_id,
                accepted,
                reason: if accepted { "y" } else { "n" }.to_string(),
                values: HashMap::new(),
            });
            remove_prompt_at(state, state.selected_prompt);
        }
        return true;
    }
    false
}

/// Handle a keypress for the focused setup FORM. Focus moves with
/// Tab/Up/Down (wrapping); the focused field's widget changes with its own
/// keys; Enter submits a `values` map (unless a required field is empty); Esc
/// cancels with an empty map.
fn handle_prompt_form_key(
    state: &mut AppState,
    key: KeyEvent,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) -> bool {
    let idx = state.selected_prompt;
    let field_count = state.pending_prompt[idx].prompt.fields.len();
    if field_count == 0 {
        return false;
    }
    let focus = state.pending_prompt[idx].form_focus.min(field_count - 1);
    state.pending_prompt[idx].form_focus = focus;

    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    match key.code {
        KeyCode::Tab => {
            let step = if shift { field_count - 1 } else { 1 };
            state.pending_prompt[idx].form_focus = (focus + step) % field_count;
            return true;
        }
        KeyCode::BackTab => {
            state.pending_prompt[idx].form_focus = (focus + field_count - 1) % field_count;
            return true;
        }
        KeyCode::Down => {
            state.pending_prompt[idx].form_focus = (focus + 1) % field_count;
            return true;
        }
        KeyCode::Up => {
            state.pending_prompt[idx].form_focus = (focus + field_count - 1) % field_count;
            return true;
        }
        KeyCode::Esc => {
            let prompt_id = state.pending_prompt[idx].prompt.prompt_id_uuid7.clone();
            let _ = ws_command_tx.send(WsCommand::SendPromptResponse {
                prompt_id,
                accepted: false,
                reason: String::new(),
                values: HashMap::new(),
            });
            remove_prompt_at(state, idx);
            return true;
        }
        KeyCode::Enter => {
            let prompt = &state.pending_prompt[idx];
            let missing = prompt
                .prompt
                .fields
                .iter()
                .enumerate()
                .any(|(i, f)| {
                    f.required
                        && prompt
                            .form_values
                            .get(i)
                            .map(|v| v.is_empty())
                            .unwrap_or(true)
                });
            if missing {
                return true;
            }
            let prompt_id = prompt.prompt.prompt_id_uuid7.clone();
            let values: HashMap<String, String> = prompt
                .prompt
                .fields
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    (
                        f.key.clone(),
                        prompt.form_values.get(i).cloned().unwrap_or_default(),
                    )
                })
                .collect();
            let _ = ws_command_tx.send(WsCommand::SendPromptResponse {
                prompt_id,
                accepted: true,
                reason: String::new(),
                values,
            });
            remove_prompt_at(state, idx);
            return true;
        }
        _ => {}
    }

    let kind = PromptFieldKind::try_from(state.pending_prompt[idx].prompt.fields[focus].kind)
        .unwrap_or(PromptFieldKind::PromptFieldText);

    match key.code {
        KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => match kind {
            PromptFieldKind::PromptFieldBoolean => {
                let current = state.pending_prompt[idx].form_values[focus].as_str();
                state.pending_prompt[idx].form_values[focus] =
                    if current == "true" { "false" } else { "true" }.to_string();
                true
            }
            PromptFieldKind::PromptFieldSelect => {
                let options = &state.pending_prompt[idx].prompt.fields[focus].options;
                if options.is_empty() {
                    return true;
                }
                let current = state.pending_prompt[idx].form_values[focus].clone();
                let pos = options.iter().position(|o| *o == current).unwrap_or(0);
                let step = if key.code == KeyCode::Left {
                    options.len() - 1
                } else {
                    1
                };
                let next = if current.is_empty() && key.code != KeyCode::Left {
                    0
                } else {
                    (pos + step) % options.len()
                };
                state.pending_prompt[idx].form_values[focus] = options[next].clone();
                true
            }
            _ => {
                if let KeyCode::Char(' ') = key.code {
                    state.pending_prompt[idx].form_values[focus].push(' ');
                }
                true
            }
        },
        KeyCode::Char('y') | KeyCode::Char('Y')
            if kind == PromptFieldKind::PromptFieldBoolean =>
        {
            state.pending_prompt[idx].form_values[focus] = "true".to_string();
            true
        }
        KeyCode::Char('n') | KeyCode::Char('N')
            if kind == PromptFieldKind::PromptFieldBoolean =>
        {
            state.pending_prompt[idx].form_values[focus] = "false".to_string();
            true
        }
        KeyCode::Char(c)
            if key.kind != KeyEventKind::Release
                && !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && matches!(
                    kind,
                    PromptFieldKind::PromptFieldText | PromptFieldKind::PromptFieldSecret
                ) =>
        {
            state.pending_prompt[idx].form_values[focus].push(c);
            true
        }
        KeyCode::Backspace
            if matches!(
                kind,
                PromptFieldKind::PromptFieldText | PromptFieldKind::PromptFieldSecret
            ) =>
        {
            state.pending_prompt[idx].form_values[focus].pop();
            true
        }
        _ => false,
    }
}

/// Remove the prompt at `idx`, keeping `selected_prompt` valid.
fn remove_prompt_at(state: &mut AppState, idx: usize) {
    state.pending_prompt.remove(idx);
    if state.pending_prompt.is_empty() {
        state.selected_prompt = 0;
    } else {
        state.selected_prompt = state.selected_prompt.min(state.pending_prompt.len() - 1);
    }
}

/// True when `prompt_id` belongs to the active credential-entry session.
fn prompt_is_credential(state: &AppState, prompt_id: &str) -> bool {
    state
        .credential_session
        .as_ref()
        .map(|s| s.fields.iter().any(|(_, id)| id == prompt_id))
        .unwrap_or(false)
}

/// Record an answered credential field and, once every field is answered, send
/// the collected values to the engine as a `set_credentials` query. Returns
/// true if the prompt was a credential field (fully handled here).
fn finish_credential_field(
    state: &mut AppState,
    prompt_id: &str,
    value: String,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) -> bool {
    if !prompt_is_credential(state, prompt_id) {
        return false;
    }
    // Record the value for this field.
    if let Some(key) = state
        .credential_session
        .as_ref()
        .and_then(|s| s.fields.iter().find(|(_, id)| id == prompt_id))
        .map(|(k, _)| k.clone())
    {
        if let Some(s) = state.credential_session.as_mut() {
            s.collected.insert(key, value);
        }
    }

    // Remove the answered prompt from the queue.
    if let Some(idx) = state
        .pending_prompt
        .iter()
        .position(|p| p.prompt.prompt_id_uuid7 == prompt_id)
    {
        remove_prompt_at(state, idx);
    }

    // All fields answered → send set_credentials and clear the session.
    let all_done = state
        .credential_session
        .as_ref()
        .map(|s| s.fields.iter().all(|(key, _)| s.collected.contains_key(key)))
        .unwrap_or(false);
    if all_done {
        let (module_name, values, ids) = {
            let s = state.credential_session.as_ref().unwrap();
            (
                s.module_name.clone(),
                s.collected.clone(),
                s.fields.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(),
            )
        };
        state.credential_session = None;
        state.pending_prompt.retain(|p| !ids.contains(&p.prompt.prompt_id_uuid7));
        if state.pending_prompt.is_empty() {
            state.selected_prompt = 0;
        } else {
            state.selected_prompt = state.selected_prompt.min(state.pending_prompt.len() - 1);
        }
        let payload = serde_json::json!({ "module_name": module_name, "values": values });
        let _ = ws_command_tx.send(WsCommand::SendQuery {
            query_id: "set_credentials".to_string(),
            sql: payload.to_string(),
        });
        // Launch only after the engine's QueryResult confirms the save (see
        // WsEvent::QueryResult) — a failed save must never launch the module.
        state.pending_launch = Some(module_name);
        state.pending_launch_confirmed = false;
    }
    true
}

/// Abort a credential-entry session: remove all of its prompts from the queue
/// and drop the session without sending anything.
fn cancel_credential_session(state: &mut AppState) {
    if let Some(s) = state.credential_session.take() {
        let ids: Vec<String> = s.fields.iter().map(|(_, id)| id.clone()).collect();
        state.pending_prompt.retain(|p| !ids.contains(&p.prompt.prompt_id_uuid7));
        if state.pending_prompt.is_empty() {
            state.selected_prompt = 0;
        } else {
            state.selected_prompt = state.selected_prompt.min(state.pending_prompt.len() - 1);
        }
    }
}

/// Ask for a module's credentials through the prompt subwindow: one PendingPrompt
/// per credential field (sensitive fields are Credential-kind / masked). When
/// all are answered, `finish_credential_field` sends `set_credentials`.
fn start_credential_session(state: &mut AppState, module: crate::db::ModuleStatus) {
    if module.credentials.is_empty() {
        return;
    }
    cancel_credential_session(state);

    let mut fields = Vec::new();
    let mut new_prompts = Vec::new();
    for field in &module.credentials {
        let prompt_id = uuid::Uuid::now_v7().to_string();
        let kind = if field.sensitive {
            PromptKind::Credential
        } else {
            PromptKind::String
        };
        let prompt_type = match kind {
            PromptKind::Boolean => PromptType::Boolean,
            PromptKind::String => PromptType::String,
            PromptKind::Credential => PromptType::Credential,
        };
        let existing = module
            .credential_values
            .get(&field.key)
            .cloned()
            .unwrap_or_default();
        let mut details = format!(
            "Please enter: {}.{}",
            field.label,
            if field.optional { " You can leave this blank." } else { "" }
        );
        if field.list {
            details.push_str(
                "\n\nYou can paste several values, one per line. If typing them by hand, separate values with commas.",
            );
        }
        if !module.description.is_empty() {
            details.push_str(&format!("\n\n{}", module.description));
        }
        let instructions = if module.setup_url.is_empty() {
            "Paste the value for this field here, then press Enter.".to_string()
        } else {
            "Open the setup link, follow the steps, then paste the value here.".to_string()
        };
        let prompt = Prompt {
            prompt_id_uuid7: prompt_id.clone(),
            prompt: "Connect Cockatiel".to_string(),
            details,
            yes_dialog: "Submit".to_string(),
            no_dialog: "Cancel".to_string(),
            timeout: 300,
            origin: module.name.clone(),
            origin_uuid7: String::new(),
            instructions,
            link: module.setup_url.clone(),
            input_label: field.label.clone(),
            prompt_type: prompt_type as i32,
            fields: Vec::new(),
        };
        new_prompts.push(PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(300),
            prompt,
            text_input: existing,
            form_values: Vec::new(),
            form_focus: 0,
        });
        fields.push((field.key.clone(), prompt_id));
    }

    state.pending_prompt.extend(new_prompts);
    state.credential_session = Some(CredentialSession {
        module_name: module.name,
        fields,
        collected: HashMap::new(),
    });
    // Bring the prompts window into focus so the user can answer.
    state.active_window = WindowId::Prompts;
}

/// Actions that the supervisor/engine actually dispatches (as opposed to
/// window-internal actions like time-window toggles, which stay in the window).
fn is_dispatchable(action: &Action) -> bool {
    matches!(
        action,
        Action::Quit
            | Action::PopOut(_)
            | Action::StartModule(_)
            | Action::StopModule(_)
            | Action::DeleteModule(_)
            | Action::ToggleAutostart(_)
            | Action::ToggleLiveOnly(_)
            | Action::EditModulePrice(_)
            | Action::EditModuleRank(_)
            | Action::EditModuleAuthority(_)
            | Action::SetModuleAuthority(_, _)
            | Action::DuplicateModule(_)
            | Action::EditCredentials(_)
            | Action::EditConfig(_)
            | Action::EditUserDbConfig
            | Action::EditTuiConfig
            | Action::ClearModuleConfig(_)
            | Action::RunTests
            | Action::UserQuery(_, _)
            | Action::TogglePipelinePause
            | Action::ToggleStreamLive
            | Action::RemoveEngine
            | Action::RestartEngine
            | Action::MoveModuleStage(_, _)
            | Action::SplitVertical
            | Action::SplitHorizontal
            | Action::JoinPanes
            | Action::WindowToggle
            | Action::OpenAddMenu
            | Action::OpenModuleBrowser
            | Action::OpenProfiles
            | Action::CreateProfile(_, _, _)
            | Action::DeleteProfile(_)
            | Action::RenameProfile(_, _)
            | Action::SetProfileActive(_)
            | Action::SetProfileStyle(_, _, _)
            | Action::SetProfileModules(_, _)
            | Action::ToggleProfileMembership { .. }
            | Action::AdoptModule(_, _)
            | Action::AuditApprove(_)
            | Action::AuditReject(_)
            | Action::AuditRefresh
            | Action::OpenDatabaseManager
            | Action::DbManagerRefresh
            | Action::DbCleanupPreview(_)
            | Action::DbCleanup(_)
            | Action::OpenRemoteNodes
            | Action::NodeRefresh
            | Action::NodeConnect { .. }
            | Action::NodeAddModules { .. }
            | Action::NodeApprove(_)
            | Action::NodeDeny(_)
            | Action::NodeSetListen { .. }
    )
}

/// Actions that only make sense against a MODULE row, and so are refused on the
/// engine row.
///
/// `StartModule` and `StopModule` are deliberately NOT in this list: the engine
/// row reuses the standard `S`/`x` start/stop keys to launch/kill the ENGINE
/// process (the dispatcher redirects them when the engine row is selected). The
/// rest resolve to a module name with no engine meaning, so they are refused
/// there rather than falling through — because the app's name resolution ends
/// at "the first known module" when no window claims a selection, and an
/// unguarded `x` with the engine row selected would otherwise kill a module the
/// operator never selected.
///
/// `EditConfig` is deliberately NOT in this list either: it is the one
/// per-module key that also means something on the engine row, where it opens
/// the ENGINE's `.env` + `config.json` instead. `TogglePipelinePause` is
/// engine-scoped rather than module-scoped and is global anyway, so it is never
/// gated.
fn is_module_scoped(action: &Action) -> bool {
    matches!(
        action,
        Action::DeleteModule(_)
            | Action::ToggleAutostart(_)
            | Action::ToggleLiveOnly(_)
            | Action::EditModulePrice(_)
            | Action::EditModuleRank(_)
            | Action::EditModuleAuthority(_)
            | Action::SetModuleAuthority(_, _)
            | Action::DuplicateModule(_)
            | Action::ClearModuleConfig(_)
            | Action::EditCredentials(_)
            | Action::RunTests
            | Action::MoveModuleStage(_, _)
    )
}

/// Write `field = value` into the module's `cockatiel_module_info.json` (the
/// manifest the engine reads the module's gates from). Returns true when the
/// file was written. The in-memory view is updated by the caller, because the
/// value's shape differs per field.
fn write_manifest_field(
    plugins: &[crate::plugins::Plugin],
    name: &str,
    field: &str,
    value: serde_json::Value,
) -> bool {
    let Some(plugin) = plugins.iter().find(|p| p.manifest.name.as_str() == name) else {
        return false;
    };
    let manifest_path = plugin.directory.join(crate::plugins::MANIFEST_FILENAME);
    let Ok(data) = std::fs::read_to_string(&manifest_path) else {
        return false;
    };
    let Ok(mut manifest) = serde_json::from_str::<serde_json::Value>(&data) else {
        return false;
    };
    manifest[field] = value;
    let Ok(pretty) = serde_json::to_string_pretty(&manifest) else {
        return false;
    };
    std::fs::write(&manifest_path, pretty).is_ok()
}

/// Whether the focused window's selection is a module, i.e. whether a
/// per-module action is meaningful right now.
///
/// Windows that do not track a module selection (the log, the chart, ...) keep
/// the historical behaviour of acting on the first known module: the default
/// is `true`, and only a window whose selection is deliberately something else
/// opts out.
fn focused_selection_is_module(state: &AppState) -> bool {
    match state.window_by_id(state.active_window) {
        Some(w) => w.selection_is_module(&state.stats),
        None => true,
    }
}

/// Actions that only make sense on the ENGINE row of the modules window — the
/// mirror of [`is_module_scoped`], and the reason the engine row is a row at
/// all: it is the one place the engine itself can be acted on.
///
/// The default is `false` (not a module → not the engine), which is what stops
/// either of these firing from a window that has no row concept at all, where
/// the app's fallback would be "the first known module".
fn is_engine_scoped(action: &Action) -> bool {
    matches!(action, Action::RemoveEngine | Action::RestartEngine)
}

/// Whether the focused window's selection is the engine row.
fn focused_selection_is_engine(state: &AppState) -> bool {
    match state.window_by_id(state.active_window) {
        Some(w) => w.selection_is_engine(&state.stats),
        None => false,
    }
}

/// The module currently selected in the active window.
fn selected_module_name(state: &AppState) -> String {
    for (_, _, _, _) in state.tree.leaves() {
        if let Some(w) = state.window_by_id(state.active_window) {
            if let Some(name) = w.selected_module_name(&state.stats) {
                return name;
            }
            break;
        }
    }
    state
        .stats
        .module_entries
        .first()
        .map(|m| m.name.clone())
        .unwrap_or_default()
}

/// The uuid7 of the held-for-audit message selected in the active window, if
/// any. The audit mirror of [`selected_module_name`]: only the audit window
/// answers, every other window returns `None`.
fn selected_audit_uuid(state: &AppState) -> Option<String> {
    state
        .window_by_id(state.active_window)
        .and_then(|w| w.selected_audit_uuid(&state.stats))
}

/// Fill in the module/window name for name-bearing actions resolved from the
/// hotkey config (which stores them with an empty payload).
fn fill_window_action(state: &AppState, window_name: &str, action: Action) -> Action {
    let name = selected_module_name(state);
    match action {
        Action::StartModule(_) => Action::StartModule(name),
        Action::StopModule(_) => Action::StopModule(name),
        Action::DeleteModule(_) => Action::DeleteModule(name),
        Action::ToggleAutostart(_) => Action::ToggleAutostart(name),
        Action::ToggleLiveOnly(_) => Action::ToggleLiveOnly(name),
        Action::EditModulePrice(_) => Action::EditModulePrice(name),
        Action::EditModuleRank(_) => Action::EditModuleRank(name),
        Action::EditModuleAuthority(_) => Action::EditModuleAuthority(name),
        Action::DuplicateModule(_) => Action::DuplicateModule(name),
        Action::EditCredentials(_) => Action::EditCredentials(name),
        Action::EditConfig(_) => Action::EditConfig(name),
        Action::ClearModuleConfig(_) => Action::ClearModuleConfig(name),
        // The audit actions resolve their target the same way a module action
        // resolves its name: the key map stores them with an empty payload and
        // `fill_window_action` fills in the selected held message's uuid7.
        Action::AuditApprove(_) => Action::AuditApprove(selected_audit_uuid(state).unwrap_or_default()),
        Action::AuditReject(_) => Action::AuditReject(selected_audit_uuid(state).unwrap_or_default()),
        // PopOut carries its own window name when the binding set one; an
        // empty payload falls back to the current
        // window (the `W` per-window popout behavior).
        Action::PopOut(inner) => {
            if inner.is_empty() {
                Action::PopOut(window_name.to_string())
            } else {
                Action::PopOut(inner)
            }
        }
        other => other,
    }
}

/// Merge an incoming stats update with the TUI-local operator fields, then
/// re-apply the on-disk config ordering before syncing module runs. The
/// reordering step is a parameter so tests can point at a scratch config.
fn apply_stats_update_with(
    state: &mut AppState,
    mut stats: db::GlobalStats,
    reorder: impl FnOnce(&mut db::GlobalStats),
) {
    stats.engine_status = state.stats.engine_status.clone();
    stats.connection = state.stats.connection.clone();
    // The chart span is an OPERATOR choice, not engine data. The
    // client's stats struct starts at the default and never sees the
    // keypresses, so replacing the whole struct would silently reset
    // the selected window on every 2s poll.
    stats.chart_time = state.stats.chart_time;
    // The metrics graph's mode/selection are operator choices too.
    stats.metrics_mode = state.stats.metrics_mode;
    stats.metrics_selected = state.stats.metrics_selected;
    stats.metrics_source = state.stats.metrics_source.clone();
    stats.metrics_window = state.stats.metrics_window;
    stats.metrics_refresh = state.stats.metrics_refresh;
    state.stats = stats;
    // Config ordering is authoritative: an out-of-order in-flight poll must
    // never snap the list back to old engine order after an optimistic move.
    reorder(&mut state.stats);
    sync_module_runs(state);
}

/// Whether `key` is Ctrl+Shift + the module "start" key. Resolves the bound
/// start key WITH Shift (Start is Shift+Space), stripping only Ctrl.
fn is_force_rebuild_start_key(
    hotkeys: &crate::hotkeys::HotkeyConfig,
    window_name: &str,
    key: KeyEvent,
) -> bool {
    if !key.modifiers.contains(KeyModifiers::CONTROL)
        || !key.modifiers.contains(KeyModifiers::SHIFT)
    {
        return false;
    }
    let base = KeyEvent::new(key.code, key.modifiers & !KeyModifiers::CONTROL);
    hotkeys
        .window_action(window_name, &base)
        .map(|a| matches!(a, Action::StartModule(_)))
        .unwrap_or(false)
}

/// When the engine reports a module as connected, promote any "starting" run
/// status to "connected".
fn sync_module_runs(state: &mut AppState) {
    let now = Instant::now();

    // 1. Promote starting → connected once the engine reports the session, and
    //    record when the engine last saw each connected/starting module.
    {
        let mut runs = state.module_runs.lock().unwrap();
        let mut started = state.module_started_at.lock().unwrap();
        let mut connected_at = state.module_connected_at.lock().unwrap();
        for entry in &state.stats.module_entries {
            if entry.status == "connected" {
                match runs.get(&entry.name).cloned().as_deref() {
                    Some("starting") => {
                        runs.insert(entry.name.clone(), "connected".to_string());
                        // A successful start clears the startup deadline so a
                        // later restart gets a fresh window.
                        started.remove(&entry.name);
                        connected_at.insert(entry.name.clone(), now);
                    }
                    // Record the last-seen-connected time for a module the
                    // engine still reports (drives the wedged-module check).
                    Some("connected") => {
                        connected_at.insert(entry.name.clone(), now);
                    }
                    _ => {}
                }
            }
        }
    }

    // 2. Overlay TUI-side lifecycle status ("building"/"starting"/...): the
    // engine only reports offline/connected, so a module mid-build or
    // mid-restart would otherwise look "offline".
    {
        let runs = state.module_runs.lock().unwrap();
        for entry in &mut state.stats.module_entries {
            if let Some(cur) = runs.get(&entry.name) {
                match cur.as_str() {
                    "building" | "starting" | "restarting" | "crashed" | "stopped" => {
                        entry.status = cur.clone();
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. Wedged-module detection. A module the engine once reported connected
    //    can stop being reported (the engine's liveness probe dropped its
    //    session) while its PROCESS stays alive — so `spawn_monitor` never sees
    //    an exit and nothing recovers it. After STALE_CONNECTED_AFTER without
    //    the engine reporting it connected, treat it as a crash and hand it to
    //    the EXISTING crash ladder (backoff + rebuild/rollback, no tight loop).
    {
        let mut runs = state.module_runs.lock().unwrap();
        let mut connected_at = state.module_connected_at.lock().unwrap();
        let mut stale: Vec<String> = Vec::new();
        for (name, status) in runs.iter() {
            if status != "connected" {
                continue;
            }
            let engine_connected = state
                .stats
                .module_entries
                .iter()
                .any(|e| &e.name == name && e.status == "connected");
            let last_seen = connected_at.get(name).copied();
            if should_restart_stale(status, engine_connected, last_seen, now, STALE_CONNECTED_AFTER) {
                stale.push(name.clone());
            }
        }
        // Apply outside the iteration: mutate `runs`/`connected_at` and log.
        // A module already being restarted is no longer "connected", so it is
        // skipped above; without a crash ladder there is nothing to drive.
        for name in stale {
            let Some(tx) = state.restart_tx.as_ref() else {
                break;
            };
            runs.insert(name.clone(), "crashed".to_string());
            connected_at.remove(&name);
            supervisor_log(
                state,
                format!(
                    "[supervisor] {} stopped responding to the engine ({}s) — restarting via the crash ladder",
                    name,
                    STALE_CONNECTED_AFTER.as_secs()
                ),
            );
            let _ = tx.send(name);
        }
    }
}

/// Adopt a module selected in the add-module browser: place the folder (move or
/// link when it lives outside the standard modules directory), register it as
/// trusted + started, add it to the engine ordering, and launch it. The engine
/// approves the connect and routes it.
fn adopt_module(
    state: &mut AppState,
    dir: &std::path::Path,
    mode: AdoptMode,
    supervisor: &mut supervisor::ProcessTable,
    plugins: &mut Vec<crate::plugins::Plugin>,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    // Validate + name the module from its manifest. Quiet: a failure is logged
    // through the log window, not printed over the live UI.
    let Some(plugin) = crate::plugins::load_plugin_quiet(dir) else {
        supervisor_log(
            state,
            format!(
                "[supervisor] {} has no valid {} — not added",
                dir.display(),
                crate::plugins::MANIFEST_FILENAME
            ),
        );
        return;
    };
    let name = plugin.manifest.name.clone();

    // Place the folder.
    let placed = match mode {
        AdoptMode::InPlace => Ok(dir.to_path_buf()),
        AdoptMode::Move => crate::supervisor::move_module_into_standard_dir(dir, &name),
        AdoptMode::Link => crate::supervisor::link_module_into_standard_dir(dir, &name),
    };
    let module_dir = match placed {
        Ok(p) => p,
        Err(e) => {
            supervisor_log(state, format!("[supervisor] could not add '{}': {}", name, e));
            return;
        }
    };

    // Re-load from the final location (a move changes the path; a symlink adds
    // one), so the plugin's directory is the one the engine crawl will see.
    let Some(plugin) = crate::plugins::load_plugin_quiet(&module_dir) else {
        supervisor_log(
            state,
            format!("[supervisor] {} did not load after placement — not added", module_dir.display()),
        );
        return;
    };
    let name = plugin.manifest.name.clone();
    let position = plugin.manifest.capabilities.clone();

    // Replace any stale runtime entry for the same name so the launch resolves
    // the new directory.
    plugins.retain(|p| p.manifest.name != name);
    plugins.push(plugin);

    // Trusted: the engine approves its connect without a prompt. It is launched
    // below, and will autostart on later launches if its manifest says so.
    crate::supervisor::register_adopted(&name, &position, 100);
    crate::supervisor::add_to_ordering(&name, &position, 100);

    if supervisor.contains_key(&name) {
        supervisor_log(state, format!("[supervisor] module '{}' re-added (already running)", name));
        return;
    }
    request_launch(state, &name, plugins, ws_command_tx, false);
    supervisor_log(
        state,
        format!("[supervisor] added module '{}' from {} — launching", name, module_dir.display()),
    );
}

/// Request a module launch by delegating it to the engine via the `module_start`
/// query. The engine owns module process supervision (start/stop/restart), so
/// the TUI no longer resolves or spawns module children locally. Returns true
/// when the request was accepted.
fn request_launch(
    state: &mut AppState,
    name: &str,
    plugins: &[crate::plugins::Plugin],
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    force: bool,
) -> bool {
    if !plugins.iter().any(|p| p.manifest.name == name) {
        return false;
    }
    // Dedup: an already-starting/building module must not double-launch, and a
    // connected one must not be restarted by an ordinary start request. The old
    // code used `supervisor.contains_key` for the "running" check plus a
    // "building"/"starting" guard; both now live in `module_runs`.
    {
        let runs = state.module_runs.lock().unwrap();
        match runs.get(name).map(|s| s.as_str()) {
            Some("building") | Some("starting") | Some("connected") => return false,
            _ => {}
        }
    }
    state
        .module_runs
        .lock()
        .unwrap()
        .insert(name.to_string(), "starting".to_string());
    // Pass the TUI-global terminal emulator so the engine can open a
    // `terminal: true` module in the operator's chosen emulator. The module's
    // own per-module setting still wins inside the engine.
    let terminal_emulator =
        crate::supervisor::read_terminal_emulator(&crate::supervisor::tui_dir().join("config.json"));
    let mut payload =
        serde_json::json!({ "name": name, "terminal_emulator": terminal_emulator });
    if force {
        payload["force"] = serde_json::json!(true);
    }
    send_engine_query(ws_command_tx, "module_start".to_string(), payload.to_string());
    supervisor_log(
        state,
        if force {
            format!("[supervisor] requested engine force-rebuild start for {name}")
        } else {
            format!("[supervisor] requested engine start for {name}")
        },
    );
    true
}

/// Act on a credential save the engine has confirmed. Runs on the periodic
/// draw tick so a result arriving without further input still launches (the
/// old input-only check could sit on a confirmed save forever).
///
/// A module that is already running must be restarted so a credential save
/// written after it started can take effect. The engine's `module_start` stops
/// any existing child before starting, so the TUI just delegates the relaunch.
fn apply_confirmed_launch(
    state: &mut AppState,
    plugins: &[crate::plugins::Plugin],
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    if !state.pending_launch_confirmed {
        return;
    }
    let Some(name) = state.pending_launch.take() else {
        state.pending_launch_confirmed = false;
        return;
    };
    state.pending_launch_confirmed = false;

    // Mark it stopped first so `request_launch`'s dedup does not treat a
    // still-"connected" module as already running and skip the relaunch.
    state
        .module_runs
        .lock()
        .unwrap()
        .insert(name.clone(), "stopped".to_string());

    if !request_launch(state, &name, plugins, ws_command_tx, false) {
        supervisor_log(
            state,
            format!(
                "[supervisor] {} credentials saved, but it could not be launched — use the start key to retry",
                name
            ),
        );
    }
}

/// The modules whose manifest has `autostart: true`. `autostart` is not a
/// parsed `ModuleManifest` field — it is read from the raw manifest JSON (the
/// same way `ToggleAutostart` flips it), so a module missing the flag or whose
/// manifest cannot be read is treated as not-autostart.
fn autostart_module_names(plugins: &[crate::plugins::Plugin]) -> Vec<String> {
    plugins
        .iter()
        .filter(|p| {
            let path = p.directory.join(crate::plugins::MANIFEST_FILENAME);
            std::fs::read_to_string(path)
                .ok()
                .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
                .and_then(|m| m.get("autostart").and_then(|v| v.as_bool()))
                .unwrap_or(false)
        })
        .map(|p| p.manifest.name.clone())
        .collect()
}

/// What autostart should do with one tagged module once the engine has reported
/// its config state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutostartDecision {
    Launch,
    /// Required credentials are missing: open the TUI credential form.
    Credentials,
    /// Missing required credentials, but the manifest declares no fields to
    /// ask for — launching would only hang, so skip and say why.
    SkipNoCredentialFields,
}

fn autostart_decision(entry: Option<&crate::db::ModuleStatus>) -> AutostartDecision {
    match entry {
        Some(m) if !m.config_complete => {
            if m.credentials.is_empty() {
                AutostartDecision::SkipNoCredentialFields
            } else {
                AutostartDecision::Credentials
            }
        }
        _ => AutostartDecision::Launch,
    }
}

/// On the first complete module-list snapshot, resume the pipeline (the engine
/// boots paused, so without this nothing would dispatch until the operator
/// pressed `p`) and open a credential session for any autostart module that is
/// still missing required credentials. Fires exactly once per TUI session.
///
/// The engine now OWNS autostart (see repo-root `ENGINE_SUPERVISION.md`): it
/// boots every `autostart && !live_only` module once at startup. The TUI
/// therefore deliberately does NOT launch autostart modules here — doing so
/// opened a SECOND window for `terminal: true` modules like term-chat.
///
/// `config_complete` is still the safety gate on the credential side: a module
/// missing required credentials opens its TUI credential session; one with no
/// credential fields to ask for is skipped with a clear log line.
async fn auto_start_once(
    state: &mut AppState,
    plugins: &[crate::plugins::Plugin],
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    let autostart: Vec<String> = autostart_module_names(plugins);
    if !autostart.is_empty() {
        supervisor_log(
            state,
            format!("[supervisor] autostart: checking {} module(s)", autostart.len()),
        );
        for name in &autostart {
            let entry = state
                .stats
                .module_entries
                .iter()
                .find(|m| &m.name == name)
                .cloned();
            match autostart_decision(entry.as_ref()) {
                AutostartDecision::Launch => {
                    // The engine already launched this autostart module at boot
                    // (see ENGINE_SUPERVISION.md); the TUI must not launch it
                    // again or a terminal module would open a second window.
                }
                AutostartDecision::Credentials => {
                    if let Some(module) = entry {
                        supervisor_log(
                            state,
                            format!(
                                "[supervisor] autostart: {} needs credentials — opening setup form",
                                name
                            ),
                        );
                        start_credential_session(state, module);
                    }
                }
                AutostartDecision::SkipNoCredentialFields => {
                    supervisor_log(
                        state,
                        format!(
                            "[supervisor] autostart: skipping {} — config is incomplete but its manifest declares no credential fields",
                            name
                        ),
                    );
                }
            }
        }
    }
    // Resume the engine pipeline so the freshly-started stack actually
    // dispatches chat. The engine boots paused to give modules time to connect;
    // at this point they are launching, so open the gate. Idempotent: if the
    // pipeline was never paused this is a `changed: false` no-op.
    send_engine_query(
        ws_command_tx,
        "pipeline_set_paused".to_string(),
        serde_json::json!({ "paused": false }).to_string(),
    );
    supervisor_log(state, "[supervisor] auto_start: pipeline resumed");
}

/// Handle a completed background launch: spawn the resolved command, wire up
/// the pipes + monitor, and set the run status. Runs on the main loop — the
/// slow part (build) already happened in the background task.
async fn handle_launch_result(
    state: &mut AppState,
    name: &str,
    result: Result<(String, Vec<String>), String>,
    supervisor: &mut supervisor::ProcessTable,
    plugins: &[crate::plugins::Plugin],
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    // The module may have been stopped (or relaunched) while the build ran.
    {
        let runs = state.module_runs.lock().unwrap();
        if runs.get(name).map(|s| s.as_str()) == Some("stopped") {
            return;
        }
    }
    if result.is_err() {
        let e = result.unwrap_err();
        state
            .module_runs
            .lock()
            .unwrap()
            .insert(name.to_string(), "crashed".to_string());
        supervisor_log(state, format!("[supervisor] Failed to launch {}: {}", name, e));
        return;
    }
    let (cmd, args) = result.unwrap();
    let Some(plugin) = plugins.iter().find(|p| p.manifest.name == name) else {
        return;
    };
    if supervisor.contains_key(name) {
        return;
    }

    let spawned = if plugin.manifest.terminal {
        // Re-run the emulator crawl so a newly installed emulator appears in
        // the module's toggle map even without opening the editor, then pick
        // the module's own terminal (first enabled in discovery order, or the
        // legacy `terminal_emulator` string); fall back to the TUI-global
        // setting, then the system default.
        // Runtime config lives in the module data dir; the install config is
        // only read as a fallback (prepare copies it when the data file is
        // missing) and is never written here.
        let data_dir = crate::paths::prepare_module_data_dir(&plugin.manifest.name, &plugin.directory)
            .unwrap_or_else(|_| crate::paths::module_data_dir(&plugin.manifest.name));
        let _ = supervisor::ensure_terminal_emulator_config(&data_dir);
        let emulator = supervisor::first_enabled_terminal_emulator(&data_dir.join("config.json"))
            .or_else(|| supervisor::read_module_terminal_emulator(&data_dir))
            .or_else(|| state.terminal_emulator.clone());
        supervisor::spawn_terminal_from_parts(
            plugin,
            &cmd,
            &args,
            emulator.as_deref(),
        )
        .await
    } else {
        supervisor::spawn_from_parts(plugin, &cmd, &args).map(|c| (c, None, None))
    };
    let (mut child, terminal_window, terminal_pidfile) = match spawned {
        Ok(pair) => pair,
        Err(e) => {
            state
                .module_runs
                .lock()
                .unwrap()
                .insert(name.to_string(), "crashed".to_string());
            supervisor_log(state, format!("[supervisor] Failed to spawn {}: {}", name, e));
            return;
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let pid = child.id();
    let proc = Arc::new(Mutex::new(supervisor::ManagedProcess {
        child,
        terminal_window,
        terminal_pidfile,
    }));
    supervisor.insert(name.to_string(), proc.clone());
    supervisor_log(
        state,
        format!("[supervisor] Launched {} (pid {}) — waiting to connect", name, pid),
    );
    state
        .module_runs
        .lock()
        .unwrap()
        .insert(name.to_string(), "starting".to_string());
    state
        .module_started_at
        .lock()
        .unwrap()
        .insert(name.to_string(), Instant::now());

    let restart_tx = state.restart_tx.clone().unwrap_or_else(|| {
        let (tx, _rx) = mpsc::unbounded_channel();
        tx
    });
    spawn_monitor(
        name.to_string(),
        proc,
        state.module_runs.clone(),
        plugin.manifest.terminal,
        state.rebuild_tx.clone().unwrap_or_else(|| {
            let (tx, _rx) = mpsc::unbounded_channel();
            tx
        }),
        restart_tx,
    );
    if let Some(pipe) = stdout {
        spawn_log_reader(
            state.module_logs.clone(),
            state.module_errors.clone(),
            state.module_last_error.clone(),
            ws_command_tx.clone(),
            name.to_string(),
            1,
            pipe,
        );
    }
    if let Some(pipe) = stderr {
        spawn_log_reader(
            state.module_logs.clone(),
            state.module_errors.clone(),
            state.module_last_error.clone(),
            ws_command_tx.clone(),
            name.to_string(),
            3,
            pipe,
        );
    }
}

/// Permanently remove a module: kill its process, drop its run state, remove it
/// from the engine's config.json ordering and from modules.json. Called after
/// the operator confirms the delete prompt.
fn delete_module(state: &mut AppState, supervisor: &mut supervisor::ProcessTable, name: &str) {
    if let Some(proc) = supervisor.remove(name) {
        let mut proc = proc.lock().unwrap();
        supervisor_log(state, format!("[supervisor] Killing {} (pid {})", name, proc.pid()));
        proc.kill();
    }
    state.module_runs.lock().unwrap().remove(name);
    supervisor::remove_from_ordering(name);
    // Also remove from modules.json via the engine registry file.
    if let Ok(data) = std::fs::read_to_string(supervisor::modules_registry_path()) {
        if let Ok(mut registry) = serde_json::from_str::<serde_json::Value>(&data) {
            if let Some(arr) = registry.as_array_mut() {
                arr.retain(|e| e.get("name").and_then(|v| v.as_str()) != Some(name));
                if let Ok(pretty) = serde_json::to_string_pretty(&registry) {
                    let _ = supervisor::write_atomic_0600(&supervisor::modules_registry_path(), &pretty);
                }
            }
        }
    }
    // Tell the engine to drop the module from `module_list` NOW — the engine
    // lists modules DISCOVERED on disk, so without this the row reappears on the
    // next poll. Transient: the engine clears the name when the module
    // reconnects and the whole file at startup, so a restarted/reconnected
    // module comes back (the folder is left in place). Best-effort.
    if let Err(e) = supervisor::add_removed_module(name) {
        supervisor_log(
            state,
            format!("[supervisor] could not record {} as removed: {}", name, e),
        );
    }
    supervisor_log(state, format!("[supervisor] deleted {}", name));
}

/// Crash-recovery ladder (unlimited retries, stability over everything):
/// 1. restart with the prebuilt binary — a system issue may be the cause
/// 2. a repeat crash within the 30-minute window escalates to a rebuild
/// 3. if the rebuild fails (or there's no source), roll back to the prebuilt
///    binary (a failed `cargo build` never clobbers the old binary)
/// 4. no binary provided → rebuild anyway
/// 5. after `CONSECUTIVE_CRASH_PROMPT` consecutive crashes, ask the operator
///    whether to disable autostart to save system resources.
async fn handle_crash(
    state: &mut AppState,
    name: &str,
    supervisor: &mut supervisor::ProcessTable,
) {
    // Respect an explicit stop, and don't stack two recoveries for one module.
    {
        let runs = state.module_runs.lock().unwrap();
        match runs.get(name).map(|s| s.as_str()) {
            Some("stopped") | Some("restarting") => return,
            _ => {}
        }
    }

    // Crash bookkeeping: a module that survived the whole window resets its
    // history, so the next one-off crash goes back to prebuilt-first. A repeat
    // crash within the window escalates to a rebuild.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let (rebuild_mode, consecutive) = {
        let mut cs = state.crash_state.lock().unwrap();
        cs.entry(name.to_string()).or_default().record_crash(now_ms)
    };

    {
        let mut runs = state.module_runs.lock().unwrap();
        runs.insert(name.to_string(), "restarting".to_string());
    }

    // Kill any leftover process before relaunching.
    if let Some(proc) = supervisor.remove(name) {
        let mut proc = proc.lock().unwrap();
        supervisor_log(state, format!("[supervisor] Killing {} (pid {})", name, proc.pid()));
        proc.kill();
    }

    // Ladder mode (decided above; the rebuild→rollback fallback happens inside
    // resolve_launch). The launch itself runs in the background so a cold
    // rebuild doesn't freeze the UI.
    let mode = if rebuild_mode {
        supervisor_log(state, format!("[supervisor] {} crashed again — rebuilding from source", name));
        supervisor::LaunchMode::Rebuild
    } else {
        supervisor::LaunchMode::Prebuilt
    };

    // Crash-loop prompt (no retry cap — just ask about autostart).
    if consecutive >= crate::app::CONSECUTIVE_CRASH_PROMPT {
        push_crash_prompt(state, name);
    }

    // Exponential backoff (1s, 2s, 4s ... capped at 10 min) so a crash loop
    // doesn't thrash the machine. The sleep runs on a background task — never
    // the main loop — and the retry channel's handler relaunches when it fires.
    let backoff = crate::app::crash_backoff(consecutive);
    supervisor_log(
        state,
        format!("[supervisor] {} crashed — relaunching in {}s (backoff)", name, backoff.as_secs()),
    );
    let Some(retry_tx) = state.retry_tx.clone() else {
        supervisor_log(state, format!("[supervisor] {} crashed — no retry channel; left stopped", name));
        return;
    };
    let name = name.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(backoff).await;
        let _ = retry_tx.send((name, mode));
    });
}

/// Whether the operator explicitly stopped `name` and no automatic recovery may
/// relaunch it. A stop (`x`) is a deliberate operator action and must win over
/// every crash-ladder entry point — the startup rebuild, the runtime restart
/// and the backoff retry all consult this (or their own "restarting" guard).
fn explicitly_stopped(state: &AppState, name: &str) -> bool {
    state
        .module_runs
        .lock()
        .unwrap()
        .get(name)
        .map(|s| s.as_str())
        == Some("stopped")
}

/// Recover a module that exited before the engine ever saw it connect (a corrupt
/// or mismatched prebuilt binary). Rebuild from source and relaunch, capped so a
/// doomed build can't loop forever.
///
/// This is one of the AUTOMATIC relaunch paths, so it respects an explicit stop
/// first: a module the operator stopped must never come back because its process
/// monitor happened to observe the deliberate exit while the run status still
/// read "starting" — that race is exactly what made `x` look like a no-op.
async fn handle_startup_crash(
    state: &mut AppState,
    name: &str,
    supervisor: &mut supervisor::ProcessTable,
    plugins: &[crate::plugins::Plugin],
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    if explicitly_stopped(state, name) {
        return;
    }
    let attempts = {
        let mut m = state.rebuild_attempts.lock().unwrap();
        let n = m.get(name).copied().unwrap_or(0);
        m.insert(name.to_string(), n + 1);
        n
    };
    if attempts >= 3 {
        supervisor_log(state, format!("[supervisor] {} crashed {}x — giving up", name, attempts + 1));
        return;
    }
    supervisor_log(state, format!("[supervisor] {} crashed — rebuilding and relaunching (attempt {})", name, attempts + 1));
    // Kill the crashed process before removing it from the table — `remove`
    // alone would orphan it (untracked, never killed on teardown).
    if let Some(proc) = supervisor.remove(name) {
        let mut proc = proc.lock().unwrap();
        proc.kill();
    }
    request_launch(state, name, plugins, ws_command_tx, false);
}

/// Set a module's autostart flag in its manifest file on disk.
fn set_autostart(plugins: &[crate::plugins::Plugin], name: &str, enabled: bool) {
    if let Some(plugin) = plugins.iter().find(|p| p.manifest.name == name) {
        let manifest_path = plugin.directory.join(crate::plugins::MANIFEST_FILENAME);
        if let Ok(data) = std::fs::read_to_string(&manifest_path) {
            if let Ok(mut manifest) = serde_json::from_str::<serde_json::Value>(&data) {
                manifest["autostart"] = serde_json::json!(enabled);
                if let Ok(pretty) = serde_json::to_string_pretty(&manifest) {
                    let _ = std::fs::write(&manifest_path, pretty);
                }
            }
        }
    }
}

/// A module keeps crashing. Ask (in the prompts window, locally — no engine
/// round-trip) whether to disable autostart to save system resources.
fn push_crash_prompt(state: &mut AppState, name: &str) {
    let prompt_id = format!("tui-local:disable-autostart:{}", name);
    if state.pending_prompt.iter().any(|p| p.prompt.prompt_id_uuid7 == prompt_id) {
        return;
    }
    let prompt = cockatiel_client::proto::Prompt {
        prompt_id_uuid7: prompt_id,
        prompt: format!("Module {} keeps crashing", name),
        details: "It is being restarted automatically (no retry cap). Would you like to disable autostart to save system resources?".to_string(),
        yes_dialog: "Yes — disable autostart".to_string(),
        no_dialog: "Keep autostart".to_string(),
        timeout: 60,
        origin: "tui".to_string(),
        origin_uuid7: String::new(),
        instructions: String::new(),
        link: String::new(),
        input_label: String::new(),
        prompt_type: 0, // unspecified → Boolean (y/n)
        fields: Vec::new(),
    };
    state.pending_prompt.push_back(crate::app::PendingPrompt {
        deadline: Instant::now() + Duration::from_secs(60),
        prompt,
        text_input: String::new(),
        form_values: Vec::new(),
        form_focus: 0,
    });
}

/// The selected prompt's link, sanitized for use by a terminal/browser.
fn selected_prompt_link(state: &AppState) -> Option<String> {
    let prompt = state.pending_prompt.get(state.selected_prompt)?;
    let url = crate::windows::prompts::sanitize_link_url(&prompt.prompt.link);
    if url.is_empty() {
        None
    } else {
        Some(url)
    }
}

/// Open the selected prompt's `setup_url` in the operator's browser.
fn open_selected_prompt_link(state: &mut AppState) {
    match selected_prompt_link(state) {
        Some(url) => match open::that(&url) {
            Ok(()) => supervisor_log(state, format!("[prompt] opening setup link: {}", url)),
            Err(e) => supervisor_log(
                state,
                format!("[prompt] could not open setup link {}: {}", url, e),
            ),
        },
        None => supervisor_log(state, "[prompt] this prompt has no setup link"),
    }
}

/// Copy the selected prompt's link through OSC-52, the clipboard escape every
/// modern terminal (and tmux/screen with passthrough enabled) understands
/// without a native clipboard dependency.
fn copy_selected_prompt_link(state: &mut AppState) {
    let Some(url) = selected_prompt_link(state) else {
        supervisor_log(state, "[prompt] this prompt has no setup link to copy");
        return;
    };
    let sequence = format!("\x1b]52;c;{}\x07", base64_encode(url.as_bytes()));
    let mut out = io::stdout().lock();
    match out
        .write_all(sequence.as_bytes())
        .and_then(|_| out.flush())
    {
        Ok(()) => supervisor_log(
            state,
            format!(
                "[prompt] copied setup link via OSC-52 (terminal clipboard support required): {}",
                url
            ),
        ),
        Err(e) => supervisor_log(state, format!("[prompt] could not copy setup link: {}", e)),
    }
}

/// Minimal base64 for the OSC-52 payload (no dependency needed for one call).
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// The human-facing title for a prompt, matching what the prompts pane shows.
fn prompt_title(prompt: &Prompt) -> String {
    if !prompt.prompt.is_empty() {
        prompt.prompt.clone()
    } else if !prompt.input_label.is_empty() {
        prompt.input_label.clone()
    } else {
        "Question".to_string()
    }
}

/// True when a prompt is a TUI-local prompt (resolved here, not the engine).
fn prompt_is_local(prompt_id: &str) -> bool {
    prompt_id.starts_with("tui-local:")
}

/// Read lines from a module's stdout/stderr pipe: show them in the TUI log
/// window, forward them to the engine so they persist in the timeline DB, and
/// record when a module emits an error so its status can show "error".
/// Route a supervisor message into the log window (instead of the terminal),
/// so starting/stopping modules never scribbles clear text over the ratatui
/// screen.
fn supervisor_log(_state: &AppState, message: impl Into<String>) {
    crate::app::supervisor_log_global(message.into());
}

/// Strip ANSI escape sequences and carriage returns from a line, so module /
/// cargo output (progress bars, colors) never corrupts the ratatui screen or
/// the log window.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    // CSI: consume params until the final byte (0x40..=0x7e).
                    chars.next();
                    for n in chars.by_ref() {
                        if (0x40..=0x7e).contains(&(n as u32)) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: consume until BEL or ST (ESC \).
                    chars.next();
                    for n in chars.by_ref() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    // Bare ESC + one char.
                    let _ = chars.next();
                }
            }
        } else if c == '\r' {
            continue;
        } else {
            out.push(c);
        }
    }
    out
}

fn spawn_log_reader(
    logs: Arc<Mutex<VecDeque<crate::windows::log::LogEntry>>>,
    errors: Arc<Mutex<HashMap<String, Instant>>>,
    last_error: Arc<Mutex<HashMap<String, String>>>,
    ws_tx: mpsc::UnboundedSender<WsCommand>,
    source: String,
    event_type: i32,
    pipe: impl std::io::Read + Send + 'static,
) {
    tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        let reader = std::io::BufReader::new(pipe);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let line = strip_ansi(&line).trim().to_string();
            if line.is_empty() {
                continue;
            }
            {
                let mut logs = logs.lock().unwrap();
                logs.push_back(crate::windows::log::LogEntry {
                    timestamp: String::new(),
                    source: source.clone(),
                    message: line.clone(),
                    event_type,
                });
                while logs.len() > 500 {
                    logs.pop_front();
                }
            }
            // Wake the draw loop so the line paints immediately rather than
            // waiting for the next periodic deadline.
            crate::app::log_wake().notify_one();
            // Error-level lines (tracing "ERROR", error: / failed / panic ...)
            // mark the module as currently erroring AND remember the line so a
            // "startup failed" status can show WHY.
            if line_indicates_error(&line) {
                errors.lock().unwrap().insert(source.clone(), Instant::now());
                last_error
                    .lock()
                    .unwrap()
                    .insert(source.clone(), line.clone());
            }
            let _ = ws_tx.send(WsCommand::SendLog {
                source: source.clone(),
                message: line,
            });
        }
    });
}

/// Best-effort detection of an error line from a module's stderr.
///
/// Matches genuine error markers only. The bare substring "error" used to be a
/// match, which falsely badged a healthy module as errored whenever a benign
/// warning merely mentioned the word — e.g. the YouTube adapter's startup
/// "gRPC transport unavailable (transport error); continuing with REST API",
/// which fires on every launch even though the REST fallback works fine.
/// Tracing errors carry an uppercase `ERROR` level token (`error!` renders as
/// `ERROR <target>: ...`); plain-printed errors use `error:` / `error …` /
/// `panic` / `failed to` / `rejected`.
fn line_indicates_error(line: &str) -> bool {
    if line.contains("ERROR") {
        return true;
    }
    let lower = line.to_ascii_lowercase();
    lower.contains("error:")
        || lower.contains("failed to")
        || lower.starts_with("error ")
        || lower.contains("panic")
        || lower.contains("rejected")
}

/// Spawn a background monitor for a just-launched module. It polls the child
/// for the process's lifetime:
///  - exits while "starting" → startup crash → auto-rebuild from source
///  - exits while "connected" → runtime crash → the crash ladder restarts it
///  - exits while "restarting"/"stopped" → deliberate (the ladder is relaunching
///    it, or the user stopped it) → silent
/// A process that is still alive but hasn't connected yet is left as
/// "starting" — sync_module_runs promotes it to "connected" the moment the
/// engine reports it. For terminal modules the launcher process (e.g.
/// osascript) detaches immediately, so exit is never a crash signal.
fn spawn_monitor(
    name: String,
    proc: Arc<Mutex<supervisor::ManagedProcess>>,
    runs: Arc<Mutex<HashMap<String, String>>>,
    is_terminal: bool,
    rebuild_tx: mpsc::UnboundedSender<String>,
    restart_tx: mpsc::UnboundedSender<String>,
) {
    tokio::spawn(async move {
        loop {
            // Crashed: the child process exited. For terminal modules the
            // launcher (e.g. osascript) detaches immediately, so instead we
            // probe the pidfile's real pid — if the module died before it ever
            // connected, treat it as a startup crash (recoverable), same as a
            // non-terminal module exiting while "starting".
            if is_terminal {
                let pidfile = proc.lock().unwrap().terminal_pidfile.clone();
                if let Some(pf) = pidfile {
                    if let Ok(pid_str) = std::fs::read_to_string(&pf) {
                        if let Ok(pid) = pid_str.trim().parse::<i32>() {
                            if !supervisor::pid_alive(pid) {
                                let status = runs
                                    .lock()
                                    .unwrap()
                                    .get(&name)
                                    .map(|s| s.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let startup = status == "starting";
                                let connected = status == "connected";
                                if startup {
                                    runs.lock().unwrap().insert(name.clone(), "crashed".to_string());
                                    // Died before the engine saw it connect —
                                    // an unexpected failure, rebuild + relaunch.
                                    let _ = rebuild_tx.send(name.clone());
                                } else if connected {
                                    runs.lock().unwrap().insert(name.clone(), "crashed".to_string());
                                    let _ = restart_tx.send(name.clone());
                                }
                                break;
                            }
                        }
                    }
                }
            } else {
                let mut guard = proc.lock().unwrap();
                match guard.child.try_wait() {
                    Ok(Some(_)) => {
                        let status = runs
                            .lock()
                            .unwrap()
                            .get(&name)
                            .map(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        let startup = status == "starting";
                        let connected = status == "connected";
                        if startup {
                            let mut r = runs.lock().unwrap();
                            r.insert(name.clone(), "crashed".to_string());
                            drop(r);
                            // A startup crash (before the engine saw it connect)
                            // is an unexpected failure — rebuild from source.
                            let _ = rebuild_tx.send(name.clone());
                        } else if connected {
                            let mut r = runs.lock().unwrap();
                            r.insert(name.clone(), "crashed".to_string());
                            drop(r);
                            // Died while running — the ladder recovers it.
                            let _ = restart_tx.send(name.clone());
                        }
                        // deliberate (restarting/stopped) → silent
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        // Can't inspect the child anymore — stop monitoring
                        // without misreporting a crash.
                        break;
                    }
                }
            }
            // Stop polling a module the user stopped.
            {
                let r = runs.lock().unwrap();
                if r.get(&name).map(|s| s.as_str()) == Some("stopped") {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    });
}

/// Keyboard pane resize: Ctrl+Alt+Left/Right/Up/Down nudges the focused leaf's
/// shared split. Positive grows the left/top child.
fn keyboard_resize_delta(code: KeyCode) -> Option<f32> {
    match code {
        KeyCode::Left | KeyCode::Up => Some(-0.02),
        KeyCode::Right | KeyCode::Down => Some(0.02),
        _ => None,
    }
}

/// Whether a mouse-down should open the pane-header dropdown immediately.
/// A divider row can also be a pane header (the lower child's row 0), so the
/// press must not open the menu when it starts a divider drag.
fn header_opens_on_press(is_header: bool, on_divider: bool) -> bool {
    is_header && !on_divider
}

/// Whether a mouse-up completes a *click* (not a drag) on a pane header.
///
/// Only a press that began on a divider records `drag_start`; the release must
/// land on the same cell for the dropdown to open. A press without a divider
/// (`None`) or a moved release is not a completed header click.
fn header_click_finished(
    drag_start: Option<(u16, u16)>,
    release: (u16, u16),
    is_header: bool,
) -> bool {
    is_header && matches!(drag_start, Some(start) if start == release)
}

#[allow(clippy::too_many_arguments)]
/// Persist the current BSP layout to disk (best-effort; a write failure is
/// logged and ignored — losing the layout is never worth crashing the TUI).
fn persist_layout(state: &AppState) {
    if let Some(path) = &state.layout_path {
        if let Err(e) = state.tree.save(path) {
            crate::app::supervisor_log_global(format!("[layout] failed to persist {}: {}", path.display(), e));
        }
    }
}

/// Dispatch a supervisor/engine action. Returns true when the app should quit.
async fn dispatch_action(
    state: &mut AppState,
    action: Action,
    supervisor: &mut supervisor::ProcessTable,
    plugins: &mut Vec<crate::plugins::Plugin>,
    port: u16,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    ws_addr: std::net::SocketAddr,
    ws_auth_token: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    match action {
        Action::Quit => {
            persist_layout(state);
            state.open_quit_prompt();
            state.force_full_redraw = true;
            return Ok(false);
        }
        Action::SplitVertical => {
            if state.tree.split_focused(crate::bsp::Axis::Vertical) {
                state.sync_active_window();
                state.force_full_redraw = true;
                persist_layout(state);
            }
            return Ok(false);
        }
        Action::SplitHorizontal => {
            if state.tree.split_focused(crate::bsp::Axis::Horizontal) {
                state.sync_active_window();
                state.force_full_redraw = true;
                persist_layout(state);
            }
            return Ok(false);
        }
        Action::JoinPanes => {
            if state.tree.join_focused() {
                state.sync_active_window();
                state.force_full_redraw = true;
                persist_layout(state);
            }
            return Ok(false);
        }
        Action::OpenUsers => {
            // Open the users panel as a sub-window: focus an existing
            // `top_users` pane if one is mounted. Never auto-splits and never
            // pops out — the user creates a users pane themselves via split +
            // the view dropdown (Ctrl+T), all their own choice.
            if state.tree.focus_view(crate::bsp::ViewType::TopUsers) {
                state.sync_active_window();
                state.announce_focus();
                state.force_full_redraw = true;
            } else {
                crate::app::supervisor_log_global(
                    "users: no top_users pane mounted — split a pane and pick top_users from the [v] view dropdown".to_string(),
                );
            }
            return Ok(false);
        }
        Action::WindowToggle => {
            // Open the view-type dropdown for the focused pane (the "window
            // toggle" — switch what window a pane shows). Same as clicking
            // the `[v]` header or Ctrl+T.
            let leaf_id = state.tree.focused_id();
            let view = state.tree.focused_view();
            state.dropdown.open(&leaf_id, view);
            state.force_full_redraw = true;
            return Ok(false);
        }
        Action::OpenAddMenu => {
            // The chooser lives in the modules window; focus it so the dialog
            // receives keys even when the global key was pressed elsewhere.
            if state.tree.focus_view(crate::bsp::ViewType::ModuleManager) {
                state.sync_active_window();
                state.announce_focus();
            }
            if let Some(w) = state.get_window_mut(WindowId::Modules) {
                w.open_add_menu_dialog();
                state.force_full_redraw = true;
            } else {
                crate::app::supervisor_log_global(
                    "add: the modules window is not mounted".to_string(),
                );
            }
            return Ok(false);
        }
        Action::OpenModuleBrowser => {
            // The browser lives in the modules window; open it there at the
            // configured modules directory.
            let start = crate::supervisor::modules_dir();
            if let Some(w) = state.get_window_mut(WindowId::Modules) {
                w.open_module_browser(start);
                state.force_full_redraw = true;
            } else {
                crate::app::supervisor_log_global(
                    "add module: the modules window is not mounted".to_string(),
                );
            }
            return Ok(false);
        }
        Action::AdoptModule(dir, mode) => {
            adopt_module(state, &dir, mode, supervisor, plugins, ws_command_tx);
            state.force_full_redraw = true;
            return Ok(false);
        }
        Action::OpenProfiles => {
            let profiles = state.stats.profiles.clone();
            let active = state.stats.active_profile.clone();
            let module_names = state
                .stats
                .module_entries
                .iter()
                // Adapters are always-on and cannot be included/excluded in a
                // profile, so they are not offered in the membership editor.
                .filter(|m| !m.profile_locked)
                .map(|m| m.name.clone())
                .collect();
            if let Some(w) = state.get_window_mut(WindowId::Modules) {
                w.open_profiles_dialog(profiles, active, module_names);
                state.force_full_redraw = true;
            } else {
                crate::app::supervisor_log_global(
                    "profiles: the modules window is not mounted".to_string(),
                );
            }
            return Ok(false);
        }
        Action::OpenDatabaseManager => {
            if let Some(w) = state.get_window_mut(WindowId::Modules) {
                w.open_db_manager_dialog();
                state.force_full_redraw = true;
            } else {
                crate::app::supervisor_log_global(
                    "database: the modules window is not mounted".to_string(),
                );
                return Ok(false);
            }
            send_engine_query(ws_command_tx, "db_info".to_string(), "SELECT 1".to_string());
            return Ok(false);
        }
        Action::DbManagerRefresh => {
            send_engine_query(ws_command_tx, "db_info".to_string(), "SELECT 1".to_string());
            return Ok(false);
        }
        Action::DbCleanupPreview(days) => {
            send_engine_query(
                ws_command_tx,
                "db_cleanup_preview".to_string(),
                serde_json::json!({ "target": "stats", "older_than_days": days }).to_string(),
            );
            return Ok(false);
        }
        Action::DbCleanup(days) => {
            send_engine_query(
                ws_command_tx,
                "db_cleanup".to_string(),
                serde_json::json!({ "target": "stats", "older_than_days": days }).to_string(),
            );
            return Ok(false);
        }
        Action::OpenRemoteNodes => {
            if let Some(w) = state.get_window_mut(WindowId::Modules) {
                w.open_remote_nodes_dialog();
                state.force_full_redraw = true;
            } else {
                supervisor_log(
                    state,
                    "[nodes] the modules window is not mounted".to_string(),
                );
                return Ok(false);
            }
            send_engine_query(ws_command_tx, "node_list".to_string(), "SELECT 1".to_string());
            return Ok(false);
        }
        Action::NodeRefresh => {
            send_engine_query(ws_command_tx, "node_list".to_string(), "SELECT 1".to_string());
            return Ok(false);
        }
        Action::NodeConnect { host, port, name } => {
            send_engine_query(
                ws_command_tx,
                "node_connect".to_string(),
                node_connect_payload(&host, port, &name),
            );
            send_engine_query(ws_command_tx, "node_list".to_string(), "SELECT 1".to_string());
            return Ok(false);
        }
        Action::NodeAddModules {
            node_id,
            system_name,
            modules,
            start,
        } => {
            queue_node_add_modules(
                state,
                node_id,
                system_name,
                modules,
                start,
                ws_command_tx,
            );
            return Ok(false);
        }
        Action::NodeApprove(node_id) => {
            send_node_mutation(
                ws_command_tx,
                "node_approve",
                serde_json::json!({ "node_id": node_id }),
            );
            return Ok(false);
        }
        Action::NodeDeny(node_id) => {
            send_node_mutation(
                ws_command_tx,
                "node_deny",
                serde_json::json!({ "node_id": node_id }),
            );
            return Ok(false);
        }
        Action::NodeSetListen {
            node_id,
            bind_addr,
            port,
            enabled,
        } => {
            send_node_mutation(
                ws_command_tx,
                "node_set_listen",
                serde_json::json!({
                    "node_id": node_id,
                    "bind_addr": bind_addr,
                    "port": port,
                    "enabled": enabled,
                }),
            );
            return Ok(false);
        }
        Action::CreateProfile(name, abbr, color) => {
            let mut payload = serde_json::json!({ "name": name });
            if !abbr.is_empty() {
                payload["abbr"] = serde_json::json!(abbr);
            }
            if !color.is_empty() {
                payload["color"] = serde_json::json!(color);
            }
            send_profile_query(ws_command_tx, state.connected, "profile_create", payload);
            return Ok(false);
        }
        Action::DeleteProfile(name) => {
            send_profile_query(ws_command_tx, state.connected, "profile_delete", serde_json::json!({ "name": name }));
            return Ok(false);
        }
        Action::RenameProfile(name, new_name) => {
            send_profile_query(
                ws_command_tx,
                state.connected,
                "profile_rename",
                serde_json::json!({ "name": name, "new_name": new_name }),
            );
            return Ok(false);
        }
        Action::SetProfileActive(name) => {
            send_profile_query(ws_command_tx, state.connected, "profile_set_active", serde_json::json!({ "name": name }));
            return Ok(false);
        }
        Action::SetProfileStyle(name, abbr, color) => {
            send_profile_query(
                ws_command_tx,
                state.connected,
                "profile_set_style",
                serde_json::json!({ "name": name, "abbr": abbr, "color": color }),
            );
            return Ok(false);
        }
        Action::SetProfileModules(name, modules) => {
            send_profile_query(
                ws_command_tx,
                state.connected,
                "profile_set_modules",
                serde_json::json!({ "name": name, "modules": modules }),
            );
            return Ok(false);
        }
        Action::ToggleProfileMembership { profile, module } => {
            // Toggle the module in the named profile's membership, like a
            // checkbox on that profile's column.
            if let Some(prof) = state.stats.profiles.iter().find(|p| p.name == profile) {
                let mut modules = prof.modules.clone();
                if let Some(pos) = modules.iter().position(|m| m == &module) {
                    modules.remove(pos);
                } else {
                    modules.push(module.clone());
                }
                modules.sort();
                send_profile_query(
                    ws_command_tx,
                    state.connected,
                    "profile_set_modules",
                    serde_json::json!({ "name": profile, "modules": modules }),
                );
                // Optimistic local update so the column reflects the toggle
                // immediately, before the next module_list poll.
                if let Some(p) = state.stats.profiles.iter_mut().find(|p| p.name == profile) {
                    p.modules = modules.clone();
                }
                let now_member = modules.iter().any(|x| x == &module);
                for m in state.stats.module_entries.iter_mut() {
                    if m.name == module {
                        m.profiles.retain(|p| p != &profile);
                        if now_member {
                            m.profiles.push(profile.clone());
                        }
                    }
                }
                state.force_full_redraw = true;
            }
            return Ok(false);
        }
        Action::PopOut(window_name) => {
            // A global `W` arrives with an empty payload: it means "pop out the
            // focused pane", exactly like the header button. Per-window
            // bindings still carry their own name.
            let window_name = if window_name.is_empty() {
                state.active_window.name().to_string()
            } else {
                window_name
            };
            state.popped_out.insert(window_name.clone());
            let exe = std::env::current_exe().unwrap_or_default();
            // A detached window is a full-screen TUI of its own, so it must get
            // its OWN terminal. Spawning it with inherited stdio gave it the
            // parent's tty, putting two ratatui renderers on one screen.
            let argv: Vec<String> = vec![
                exe.to_string_lossy().to_string(),
                "--detached".to_string(),
                window_name.clone(),
                "--ws-addr".to_string(),
                ws_addr.to_string(),
                "--ws-token".to_string(),
                ws_auth_token.to_string(),
            ];
            let title = format!("popout:{}", window_name);
            if let Err(e) = crate::supervisor::spawn_in_new_terminal(
                &argv,
                &title,
                state.terminal_emulator.as_deref(),
            ) {
                // Fall back to nothing rather than corrupting the parent: an
                // inherited-tty spawn would scribble over the live UI.
                crate::app::supervisor_log_global(format!(
                    "[supervisor] could not open a window for '{}': {}",
                    window_name, e
                ));
            }
        }
        Action::StartModule(name) => {
            // The standard start key (`S`) means something different on the
            // engine row: it launches the ENGINE process rather than a module.
            // The redirect is checked here, not in `is_module_scoped`, so the
            // "first known module" fallback never eats the engine case.
            if focused_selection_is_engine(state) {
                let outcome = start_engine(
                    state,
                    supervisor,
                    supervisor::launch_engine,
                    || {
                        std::net::TcpStream::connect_timeout(
                            &format!("127.0.0.1:{}", port).parse().unwrap(),
                            std::time::Duration::from_millis(300),
                        )
                        .is_ok()
                    },
                );
                // "Start" means "make it run". A running-but-paused engine is
                // exactly the trap of seeing "already listening" while nothing
                // moves, so a successful start re-opens the pipeline. The
                // resume is idempotent: if it was never paused this is a
                // `changed: false` no-op, so sending it unconditionally on a
                // resumed outcome is safe even when the local belief is stale.
                if outcome.resume_pipeline() {
                    send_engine_query(
                        ws_command_tx,
                        "pipeline_set_paused".to_string(),
                        serde_json::json!({ "paused": false }).to_string(),
                    );
                }
                supervisor_log(state, engine_start_note(&outcome));
                return Ok(false);
            }
            if plugins.iter().any(|p| p.manifest.name == name) {
                // If the module declares credentials it doesn't have yet,
                // ask for them via the prompt subwindow instead of launching a
                // process that would hang waiting for interactive input.
                let needs_creds = state
                    .stats
                    .module_entries
                    .iter()
                    .find(|m| m.name == name)
                    .map(|m| !m.config_complete && !m.credentials.is_empty())
                    .unwrap_or(false);
                if needs_creds {
                    if let Some(module) = state
                        .stats
                        .module_entries
                        .iter()
                        .find(|m| m.name == name)
                        .cloned()
                    {
                        start_credential_session(state, module);
                    }
                } else {
                    request_launch(state, &name, plugins, ws_command_tx, false);
                }
            }
        }
        Action::StopModule(name) => {
            // The standard stop key (`x`), on the engine row, kills the ENGINE
            // process. Same redirect rationale as `StartModule` above.
            if focused_selection_is_engine(state) {
                let outcome = stop_engine(state, supervisor);
                supervisor_log(state, engine_stop_note(&outcome));
                return Ok(false);
            }
            // Mark the explicit stop BEFORE killing. The process monitor reads
            // this status when it observes the child's exit, so setting it first
            // guarantees the monitor sees "stopped" and breaks silently instead
            // of racing the kill and handing the module to the crash ladder —
            // which is what let an explicitly-stopped module come back and made
            // `x` look like a no-op while a prompt was pending.
            state
                .module_runs
                .lock()
                .unwrap()
                .insert(name.clone(), "stopped".to_string());
            // A stopped module can no longer answer prompts: drop its queued
            // prompts (and cancel a credential entry / a pending post-save
            // launch aimed at it) so nothing stale lingers and no answer is
            // sent to a dead module.
            if state
                .credential_session
                .as_ref()
                .map(|s| s.module_name == name)
                .unwrap_or(false)
            {
                cancel_credential_session(state);
            }
            if state.pending_launch.as_deref() == Some(name.as_str()) {
                state.pending_launch = None;
                state.pending_launch_confirmed = false;
            }
            state.pending_prompt.retain(|p| p.prompt.origin != name);
            if state.pending_prompt.is_empty() {
                state.selected_prompt = 0;
            } else {
                state.selected_prompt = state
                    .selected_prompt
                    .min(state.pending_prompt.len() - 1);
            }
            send_engine_query(
                ws_command_tx,
                "module_stop".to_string(),
                serde_json::json!({ "name": name }).to_string(),
            );
            supervisor_log(state, format!("[supervisor] requested engine stop for {name}"));
        }
        Action::DuplicateModule(name) => {
            // Copy the selected module under a NEW name: the engine assigns a
            // fresh instance UUID on connect and it runs as its own process.
            // It shares the original's binary + config (same directory).
            let Some(plugin) = plugins.iter().find(|p| p.manifest.name == name).cloned() else {
                supervisor_log(state, format!("[supervisor] cannot copy '{}' — not a discovered module", name));
                return Ok(false);
            };
            let new_name = {
                let mut n = 1u32;
                loop {
                    let candidate = format!("{}-{}", name, n);
                    let taken = plugins.iter().any(|p| p.manifest.name == candidate)
                        || state.stats.module_entries.iter().any(|m| m.name == candidate);
                    if !taken {
                        break candidate;
                    }
                    n += 1;
                }
            };
            // Register it (auto-approved — it's a copy of a trusted module) and
            // add it to the pipeline ordering so the engine routes to it.
            supervisor::register_module_approved(&new_name, &plugin.manifest.capabilities, 100);
            supervisor::add_to_ordering(&new_name, &plugin.manifest.capabilities, 100);
            let mut manifest = plugin.manifest.clone();
            manifest.name = new_name.clone();
            plugins.push(crate::plugins::Plugin {
                manifest,
                directory: plugin.directory.clone(),
            });
            supervisor_log(
                state,
                format!("[supervisor] copied {} → {} (new instance UUID + own process)", name, new_name),
            );
            request_launch(state, &new_name, &*plugins, ws_command_tx, false);
        }
        Action::DeleteModule(name) => {
            // Confirm before destroying the module's registration.
            let prompt_id = format!("tui-local:delete-module:{}", name);
            if !state.pending_prompt.iter().any(|p| p.prompt.prompt_id_uuid7 == prompt_id) {
                let prompt = cockatiel_client::proto::Prompt {
                    prompt_id_uuid7: prompt_id,
                    prompt: format!("Delete {}?", name),
                    details: "This KILLS the module process and removes it from modules.json + the engine's config.json ordering, and hides it from the engine now. It is NOT permanent: the module folder is left in place, and the module will reappear if it reconnects or the engine/stack restarts (a restart re-discovers every module).".to_string(),
                    yes_dialog: "Yes — delete module".to_string(),
                    no_dialog: "Cancel".to_string(),
                    timeout: 60,
                    origin: "tui".to_string(),
                    origin_uuid7: String::new(),
                    instructions: String::new(),
                    link: String::new(),
                    input_label: String::new(),
                    prompt_type: 0, // unspecified → Boolean (y/n)
                    fields: Vec::new(),
                };
                state.pending_prompt.push_back(crate::app::PendingPrompt {
                    deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
                    prompt,
                    text_input: String::new(),
                    form_values: Vec::new(),
                    form_focus: 0,
                });
                state.active_window = WindowId::Prompts;
            }
            supervisor_log(state, format!("[supervisor] delete requested for {} — awaiting confirmation", name));
        }
        Action::ToggleAutostart(name) => {
            // `a` OPENS A CONFIRMATION DIALOG rather than writing immediately,
            // so the operator sees exactly what it is about to change (and a new
            // operator learns what autostart means). The dialog resolves to
            // `SetAutostart` on confirm; the write lives there.
            let current = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
                .map(|m| m.autostart)
                .unwrap_or(false);
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.open_autostart_dialog(name, current);
            }
        }
        Action::SetAutostart(name, enable) => {
            // Write the chosen value to the module's manifest file AND the
            // in-memory view so the `A` marker updates immediately (the engine's
            // module_list only reports the manifest value on the next poll, and
            // even then it reflects a rediscovery, so the change would otherwise
            // look like it did nothing on screen).
            let mut wrote = false;
            if let Some(plugin) = plugins.iter().find(|p| p.manifest.name == name) {
                let manifest_path = plugin.directory.join(crate::plugins::MANIFEST_FILENAME);
                if let Ok(data) = std::fs::read_to_string(&manifest_path) {
                    if let Ok(mut manifest) = serde_json::from_str::<serde_json::Value>(&data) {
                        manifest["autostart"] = serde_json::json!(enable);
                        if let Ok(pretty) = serde_json::to_string_pretty(&manifest) {
                            let _ = std::fs::write(&manifest_path, pretty);
                            wrote = true;
                        }
                        for m in &mut state.stats.module_entries {
                            if m.name == name {
                                m.autostart = enable;
                            }
                        }
                    }
                }
            }
            if wrote {
                supervisor_log(
                    state,
                    format!(
                        "[supervisor] {} autostart {}",
                        name,
                        if enable { "enabled" } else { "disabled" }
                    ),
                );
            }
        }
        Action::ToggleLiveOnly(name) => {
            // `Shift+L` OPENS A CONFIRMATION DIALOG rather than writing
            // immediately, mirroring the autostart toggle. The dialog resolves
            // to `SetLiveOnly` on confirm; the write lives there.
            let current = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
                .map(|m| m.live_only)
                .unwrap_or(false);
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.open_live_only_dialog(name, current);
            }
        }
        Action::SetLiveOnly(name, enable) => {
            // Write the chosen value to the module's manifest file AND the
            // in-memory view so the `L` marker updates immediately.
            let mut wrote = false;
            if let Some(plugin) = plugins.iter().find(|p| p.manifest.name == name) {
                let manifest_path = plugin.directory.join(crate::plugins::MANIFEST_FILENAME);
                if let Ok(data) = std::fs::read_to_string(&manifest_path) {
                    if let Ok(mut manifest) = serde_json::from_str::<serde_json::Value>(&data) {
                        manifest["live_only"] = serde_json::json!(enable);
                        if let Ok(pretty) = serde_json::to_string_pretty(&manifest) {
                            let _ = std::fs::write(&manifest_path, pretty);
                            wrote = true;
                        }
                        for m in &mut state.stats.module_entries {
                            if m.name == name {
                                m.live_only = enable;
                            }
                        }
                    }
                }
            }
            if wrote {
                supervisor_log(
                    state,
                    format!(
                        "[supervisor] {} live only {}",
                        name,
                        if enable { "enabled" } else { "disabled" }
                    ),
                );
            }
        }
        Action::EditModulePrice(name) => {
            // `C`: open a text editor for the module's price (points). The
            // editor resolves to `SetModulePrice`.
            let current = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
                .map(|m| m.price.to_string())
                .unwrap_or_default();
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.open_price_dialog(name, current);
            }
        }
        Action::EditModuleRank(name) => {
            // `R`: open a text editor for the module's minimum rank (0-1). The
            // editor resolves to `SetModuleRank`.
            let current = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
                .map(|m| format!("{:.2}", m.min_rank))
                .unwrap_or_default();
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.open_rank_dialog(name, current);
            }
        }
        Action::EditModuleAuthority(name) => {
            // `G`: open the permissions popup for the selected module. The
            // popup resolves to `SetModuleAuthority` on Enter.
            let current = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
                .map(|m| m.authority)
                .unwrap_or(2);
            let tiers = state.stats.authority_tiers.clone();
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.open_authority_dialog(name, current, tiers);
            }
        }
        Action::SetModuleAuthority(name, authority) => {
            // Write the chosen tier to the module manifest and update the row
            // immediately, so the tag changes without waiting for a rediscovery.
            let wrote = write_manifest_field(
                plugins,
                &name,
                "authority",
                serde_json::json!(authority),
            );
            for m in &mut state.stats.module_entries {
                if m.name == name {
                    m.authority = authority;
                }
            }
            if wrote {
                supervisor_log(
                    state,
                    format!("[supervisor] {} authority set to {}", name, authority),
                );
            }
        }
        Action::SetModulePrice(name, value) => {
            // Empty input = free (0). The editor only feeds digits, but parse
            // defensively anyway.
            let price: u32 = value.trim().parse().unwrap_or(0);
            let wrote = write_manifest_field(plugins, &name, "price", serde_json::json!(price));
            for m in &mut state.stats.module_entries {
                if m.name == name {
                    m.price = price;
                }
            }
            if wrote {
                supervisor_log(state, format!("[supervisor] {} cost set to {}p", name, price));
            }
        }
        Action::SetModuleRank(name, value) => {
            // The gate is a 0-1 number; clamp so a typo can never store a value
            // outside the range the engine compares against.
            let rank: f32 = value.trim().parse::<f32>().unwrap_or(0.0).clamp(0.0, 1.0);
            let wrote = write_manifest_field(plugins, &name, "min_rank", serde_json::json!(rank));
            for m in &mut state.stats.module_entries {
                if m.name == name {
                    m.min_rank = rank;
                }
            }
            if wrote {
                supervisor_log(
                    state,
                    format!("[supervisor] {} rank gate set to {:.2}", name, rank),
                );
            }
        }
        Action::EditCredentials(name) => {
            // Open the credential form for the selected module
            let module = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
                .cloned();
            if let Some(module) = module {
                if !module.credentials.is_empty() {
                    start_credential_session(state, module);
                }
            }
        }
        Action::EditUserDbConfig => {
            // Open the user database's own config.json (rank decay / score
            // divisor). The user-db is self-contained and reads only this file;
            // the editor writes it back and the db re-reads on its ticker.
            let dir = supervisor::user_db_dir();
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.start_config_editor(
                    crate::app::ConfigTarget::UserDb,
                    "user-db",
                    dir,
                );
                state.active_window = WindowId::Modules;
                supervisor_log(
                    state,
                    "[supervisor] editing user-db config (w/s move, Enter to edit, Esc save+exit)",
                );
            }
        }
        Action::EditTuiConfig => {
            // Open the TUI's own config.json (launch_engine / auto_start /
            // terminal_emulator, ...). Missing keys are backfilled by
            // ensure_tui_config first, so the option the operator wants is
            // always present to edit.
            let dir = supervisor::tui_dir();
            supervisor::ensure_tui_config(&dir.join("config.json"));
            if let Some(window) = state.get_window_mut(WindowId::Modules) {
                window.start_config_editor(
                    crate::app::ConfigTarget::Tui,
                    "tui",
                    dir,
                );
                state.active_window = WindowId::Modules;
                supervisor_log(
                    state,
                    "[supervisor] editing TUI config (w/s move, Enter to edit, Esc save+exit)",
                );
            }
        }
        Action::EditConfig(name) => {
            // The EDIT key against the SELECTED row, and the two rows are
            // different things: a module row opens that module's `.env` +
            // `config.json`, the engine row opens the ENGINE's. Same editor
            // both times — it already masks `.env`, which is where the engine
            // keeps its PIN, and already writes both files back. The modules
            // window answers for the engine because the engine is not a plugin,
            // so nothing else can; a module row defers to the plugin manifest,
            // which is where a module's directory lives.
            let stats = std::mem::take(&mut state.stats);
            let target = state
                .get_window_mut(WindowId::Modules)
                .and_then(|w| w.config_editor_target(&stats));
            state.stats = stats;
            let target = target.or_else(|| {
                plugins
                    .iter()
                    .find(|p| p.manifest.name == name)
                    .map(|p| (crate::app::ConfigTarget::Module, name.clone(), p.directory.clone()))
            }).or_else(|| {
                // Remote module aliases are not local plugins, but the engine
                // still reports them in module_list; their config lives in the
                // TUI data dir, so use that for both install and data dir.
                state
                    .stats
                    .module_entries
                    .iter()
                    .any(|m| m.name == name)
                    .then(|| {
                        (
                            crate::app::ConfigTarget::Module,
                            name.clone(),
                            crate::paths::module_data_dir(&name),
                        )
                    })
            });
            match target {
                Some((crate::app::ConfigTarget::Module, label, install_dir)) => {
                    if let Some(window) = state.get_window_mut(WindowId::Modules) {
                        window.start_module_config_editor(&label, &install_dir);
                        state.active_window = WindowId::Modules;
                        supervisor_log(state, format!("[supervisor] editing config for {} in the data dir (w/s move, Enter to edit, Esc save+exit)", label));
                    }
                }
                Some((kind, label, dir)) => {
                    if let Some(window) = state.get_window_mut(WindowId::Modules) {
                        window.start_config_editor(kind, &label, dir);
                        state.active_window = WindowId::Modules;
                        supervisor_log(state, format!("[supervisor] editing config for {} (w/s move, Enter to edit, Esc save+exit)", label));
                    }
                }
                None => supervisor_log(state, format!("[supervisor] cannot edit config for '{}' — not a discovered module", name)),
            }
        }
        Action::ClearModuleConfig(name) => {
            // Ask the operator first (prompts window, locally — no engine
            // round-trip), then empty the module's config values.
            let prompt_id = format!("tui-local:clear-config:{}", name);
            if !state.pending_prompt.iter().any(|p| p.prompt.prompt_id_uuid7 == prompt_id) {
                let prompt = cockatiel_client::proto::Prompt {
                    prompt_id_uuid7: prompt_id,
                    prompt: format!("Clear {}'s config?", name),
                    details: "This will empty every value in the module's .env and config.json (keys and structure stay). You will need to re-enter credentials/settings before the module can run.".to_string(),
                    yes_dialog: "Yes — clear all values".to_string(),
                    no_dialog: "Cancel".to_string(),
                    timeout: 60,
                    origin: "tui".to_string(),
                    origin_uuid7: String::new(),
                    instructions: String::new(),
                    link: String::new(),
                    input_label: String::new(),
                    prompt_type: 0, // unspecified → Boolean (y/n)
                    fields: Vec::new(),
                };
                state.pending_prompt.push_back(crate::app::PendingPrompt {
                    deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
                    prompt,
                    text_input: String::new(),
                    form_values: Vec::new(),
                    form_focus: 0,
                });
                state.active_window = WindowId::Prompts;
            }
            supervisor_log(state, format!("[supervisor] clear config requested for {} — awaiting confirmation", name));
        }
        Action::RunTests => {
            // Run the compliance suite against the selected module.
            supervisor_log(state, "[supervisor] test run requested");
            if !state.connected {
                supervisor_log(state, "[supervisor] cannot run tests — engine disconnected");
                return Ok(false);
            }
            let selected_name = selected_module_name(state);
            let payload = serde_json::json!({
                "suite": "all",
                "module": selected_name,
                "iterations": 20,
            });
            send_engine_query(
                ws_command_tx,
                "test_run".to_string(),
                payload.to_string(),
            );
        }
        Action::UserQuery(query_id, sql) => {
            // One-shot user-database query from the detached users window.
            send_engine_query(ws_command_tx, query_id, sql);
        }
        Action::AuditApprove(uuid7) => {
            // Approve a held-for-audit message, then re-fetch the list so the
            // row leaves the pane without waiting for the next poll tick.
            if let Some(msg) = audit_action_blocked(state.connected, &uuid7) {
                supervisor_log(state, msg);
                return Ok(false);
            }
            send_audit_action(ws_command_tx, "audit_approve", &uuid7, state.audit_limit);
        }
        Action::AuditReject(uuid7) => {
            if let Some(msg) = audit_action_blocked(state.connected, &uuid7) {
                supervisor_log(state, msg);
                return Ok(false);
            }
            send_audit_action(ws_command_tx, "audit_reject", &uuid7, state.audit_limit);
        }
        Action::AuditRefresh => {
            if !state.connected {
                supervisor_log(state, "[supervisor] cannot refresh the audit list — engine disconnected");
                return Ok(false);
            }
            send_engine_query(ws_command_tx, "audit_list".to_string(), audit_list_payload(state.audit_limit));
        }
        Action::TogglePipelinePause => {
            // The gate lives in the engine, so an unreachable engine is the one
            // case where the toggle cannot be honoured — say so instead of
            // firing a query into a dead socket.
            if !state.connected {
                supervisor_log(state, "[supervisor] cannot toggle the pipeline pause — engine disconnected");
                return Ok(false);
            }
            // ALWAYS send the toggle; the ENGINE is the authority on whether it
            // can open the gate. It used to short-circuit here when the TUI's
            // cached `blocked_reason` was set — but that cache can be stale (a
            // dropped `db_status` after the dependency recovered leaves it stuck
            // on Some), and then `p` silently did nothing forever. The engine's
            // `pipeline_set_paused` already handles the blocked case: it records
            // a deferred resume and answers with the block still set, which the
            // response updates the UI from.
            send_engine_query(
                ws_command_tx,
                "pipeline_set_paused".to_string(),
                pipeline_pause_toggle_sql(state.stats.pipeline_paused),
            );
        }
        Action::ToggleStreamLive => {
            // Force the engine's stream-liveness override to the OPPOSITE of the
            // current effective state, so live-only modules can be exercised
            // before (or independently of) a real stream.
            if !state.connected {
                supervisor_log(state, "[supervisor] cannot toggle stream live — engine disconnected");
                return Ok(false);
            }
            send_engine_query(
                ws_command_tx,
                "stream_set_live".to_string(),
                serde_json::json!({ "live": !state.stats.stream_live }).to_string(),
            );
            supervisor_log(
                state,
                format!(
                    "[supervisor] stream marked {}",
                    if state.stats.stream_live { "offline" } else { "live" }
                ),
            );
        }
        // The two engine-only actions, guarded HERE rather than at the key
        // site, so no path into dispatch can skip the check. `is_engine_scoped`
        // keeps the list and the guard in one place; the arm before them turns
        // a press on the wrong row into a sentence instead of an action on
        // something the operator never selected.
        a if is_engine_scoped(&a) && !focused_selection_is_engine(state) => {
            supervisor_log(
                state,
                format!(
                    "[supervisor] {} only applies to the engine row — select it first",
                    action_label(&a)
                ),
            );
        }
        Action::RemoveEngine => {
            // X is destructive enough to confirm first (same local prompt
            // pattern as DeleteModule/ClearModuleConfig). Already-gone/pending
            // cases just report through begin_engine_removal.
            if state.stats.engine_removed || state.pending_engine_removal.is_some() {
                begin_engine_removal(state, ws_command_tx);
            } else {
                let prompt_id = "tui-local:remove-engine";
                if !state
                    .pending_prompt
                    .iter()
                    .any(|p| p.prompt.prompt_id_uuid7 == prompt_id)
                {
                    let prompt = cockatiel_client::proto::Prompt {
                        prompt_id_uuid7: prompt_id.to_string(),
                        prompt: "Remove the engine from this TUI?".to_string(),
                        details: "This asks the engine to shut down (if shutdown_on_request is enabled in its config.json) and then stops this TUI from connecting to it. The engine's config and .env are untouched; running the TUI again brings it back.".to_string(),
                        yes_dialog: "Yes — remove engine".to_string(),
                        no_dialog: "Cancel".to_string(),
                        timeout: 60,
                        origin: "tui".to_string(),
                        origin_uuid7: String::new(),
                        instructions: String::new(),
                        link: String::new(),
                        input_label: String::new(),
                        prompt_type: 0,
                        fields: Vec::new(),
                    };
                    state.pending_prompt.push_back(crate::app::PendingPrompt {
                        deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
                        prompt,
                        text_input: String::new(),
                        form_values: Vec::new(),
                        form_focus: 0,
                    });
                    state.active_window = WindowId::Prompts;
                }
                supervisor_log(state, "[supervisor] remove engine requested — awaiting confirmation");
            }
        }
        Action::RestartEngine => {
            // The launcher is the same function the startup launch site uses;
            // `restart_engine` takes it as an argument only so the sequence is
            // testable without an engine binary.
            let outcome = restart_engine(state, supervisor, supervisor::launch_engine);
            supervisor_log(state, restart_note(&outcome));
        }
        Action::MoveModuleStage(name, direction) => {
            // Shift+arrow in the modules window: rewrite the module's (or its
            // whole linked group's) position in the engine's config.json
            // ordering lists AND move it in the TUI's view so the row jumps to
            // its new group immediately. Control and adapter groups are fixed,
            // so they are rejected here as well as in the window/resolver.
            let Some(selected) = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == name)
            else {
                return Ok(false);
            };
            if selected.is_control
                || selected.is_adapter
                || matches!(selected.position.as_str(), "input" | "control" | "adapter" | "adapters")
            {
                return Ok(false);
            }
            let members = crate::windows::modules::linked_group_members(&state.stats, &name);
            let root = members.first().cloned().unwrap_or_else(|| name.clone());
            if let Some(root_entry) = state.stats.module_entries.iter().find(|m| m.name == root) {
                if root_entry.is_control || root_entry.is_adapter {
                    return Ok(false);
                }
            }
            let from = state
                .stats
                .module_entries
                .iter()
                .find(|m| m.name == root)
                .or_else(|| state.stats.module_entries.iter().find(|m| m.name == name))
                .map(|m| m.position.clone())
                .unwrap_or_else(|| selected.position.clone());
            match supervisor::move_module_group_by_direction(
                None,
                &root,
                &members,
                &from,
                direction,
            ) {
                Ok(Some(new_pos)) => {
                    // Re-apply the config's authoritative ordering + positions
                    // locally so the moved row jumps to its new spot NOW — the
                    // engine's next module_list poll reports the same order, so
                    // the view and the poll agree and nothing flickers back.
                    supervisor::reorder_module_entries(&mut state.stats);
                    // The cursor follows the moved block's root to its new row.
                    let name_for_select = root.clone();
                    let stats_snapshot = state.stats.clone();
                    if let Some(win) = state.get_window_mut(WindowId::Modules) {
                        win.select_module_name(&name_for_select, &stats_snapshot);
                    }
                    supervisor_log(
                        state,
                        format!(
                            "[supervisor] moved {} (group: {}) {} → {} (config.json rewritten; a running engine re-reads the ordering live)",
                            root,
                            members.join(", "),
                            from,
                            new_pos
                        ),
                    );
                }
                Ok(None) => {
                    // A no-op (a fixed group, or a module already at the stage
                    // edge): nothing to rewrite. The press was still consumed.
                    return Ok(false);
                }
                Err(e) => {
                    supervisor_log(
                        state,
                        format!("[supervisor] could not move {}: {}", root, e),
                    );
                    return Ok(false);
                }
            }
        }
        _ => {}
    }
    Ok(false)
}

/// The `sql` payload for a pause toggle. `paused` is the state we currently
/// believe the engine is in, so the toggle asks for its negation — the engine
/// treats a repeat as idempotent (`changed: false`) rather than an error, which
/// is what makes a stale view safe here instead of harmful.
fn pipeline_pause_toggle_sql(paused: bool) -> String {
    serde_json::json!({ "paused": !paused }).to_string()
}

/// Send a one-shot query to the engine (via the WebSocket command channel).
fn send_engine_query(ws_command_tx: &mpsc::UnboundedSender<WsCommand>, query_id: String, sql: String) {
    let _ = ws_command_tx.send(WsCommand::SendQuery { query_id, sql });
}

/// The existing local base module name to share settings with for a remote
/// source module, if one is present in the current snapshot. A module whose
/// own name matches, or whose `derived_from` names the source, counts.
fn find_share_base_module(stats: &crate::db::GlobalStats, source: &str) -> Option<String> {
    stats.module_entries.iter().find_map(|m| {
        if m.name == source {
            Some(m.name.clone())
        } else if m.derived_from.as_deref() == Some(source) {
            Some(source.to_string())
        } else {
            None
        }
    })
}

fn send_node_add_modules_query(
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    node_id: &str,
    system_name: &str,
    modules: &[String],
    start: bool,
    share_settings: &HashMap<String, String>,
) {
    let mut payload = serde_json::json!({
        "node_id": node_id,
        "system_name": system_name,
        "modules": modules,
        "start": start,
    });
    if !share_settings.is_empty() {
        payload["share_settings"] = serde_json::json!(share_settings);
    }
    send_engine_query(ws_command_tx, "node_add_modules".to_string(), payload.to_string());
    send_engine_query(ws_command_tx, "node_list".to_string(), "SELECT 1".to_string());
    send_engine_query(ws_command_tx, "module_list".to_string(), "SELECT 1".to_string());
}

/// Handle `Action::NodeAddModules`: if any selected source module has a local
/// base with the same name, queue one TUI-local "Share settings?" prompt per
/// match and hold the engine request until they are answered. With no matches
/// the request goes out immediately, exactly as before.
fn queue_node_add_modules(
    state: &mut AppState,
    node_id: String,
    system_name: String,
    modules: Vec<String>,
    start: bool,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    let matches: Vec<(String, String)> = modules
        .iter()
        .filter_map(|source| {
            find_share_base_module(&state.stats, source)
                .map(|base| (source.clone(), base))
        })
        .collect();
    if matches.is_empty() {
        send_node_add_modules_query(
            ws_command_tx,
            &node_id,
            &system_name,
            &modules,
            start,
            &HashMap::new(),
        );
        return;
    }

    let mut request = crate::app::PendingNodeAddModules {
        node_id,
        system_name: system_name.clone(),
        modules,
        start,
        share_settings: HashMap::new(),
        choices: Vec::new(),
    };
    for (source, base) in matches {
        state.local_prompt_seq = state.local_prompt_seq.wrapping_add(1);
        let prompt_id = format!(
            "tui-local:share-settings:{}:{}",
            state.local_prompt_seq, source
        );
        let alias = format!("{}-{}", system_name, source);
        let prompt = cockatiel_client::proto::Prompt {
            prompt_id_uuid7: prompt_id.clone(),
            prompt: "Share settings?".to_string(),
            details: format!(
                "{} looks like it's the {} module, would you like to use the same settings?",
                alias, base
            ),
            yes_dialog: "Yes — use same settings".to_string(),
            no_dialog: "No — keep separate".to_string(),
            timeout: 60,
            origin: "tui".to_string(),
            origin_uuid7: String::new(),
            instructions: String::new(),
            link: String::new(),
            input_label: String::new(),
            prompt_type: 0,
            fields: Vec::new(),
        };
        state.pending_prompt.push_back(crate::app::PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(60),
            prompt,
            text_input: String::new(),
            form_values: Vec::new(),
            form_focus: 0,
        });
        request.choices.push(crate::app::PendingShareChoice {
            source,
            base,
            prompt_id,
        });
    }
    state.pending_node_adds.push_back(request);
    state.active_window = WindowId::Prompts;
}

/// Resolve one queued "Share settings?" prompt (yes/no or timeout/none).
/// Returns true when `prompt_id` belonged to a pending node-add request. Once
/// the request has no unanswered choices left, the `node_add_modules` query is
/// finally sent with the collected `share_settings` (omitted when empty).
fn resolve_share_settings_prompt(
    state: &mut AppState,
    prompt_id: &str,
    accepted: bool,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
) -> bool {
    let mut found = false;
    let mut completed_index = None;
    for (idx, request) in state.pending_node_adds.iter_mut().enumerate() {
        let Some(pos) = request
            .choices
            .iter()
            .position(|choice| choice.prompt_id == prompt_id)
        else {
            continue;
        };
        let choice = request.choices.remove(pos);
        if accepted {
            request
                .share_settings
                .insert(choice.source, choice.base);
        }
        if request.choices.is_empty() {
            completed_index = Some(idx);
        }
        found = true;
        break;
    }
    if let Some(idx) = completed_index {
        if let Some(request) = state.pending_node_adds.remove(idx) {
            send_node_add_modules_query(
                ws_command_tx,
                &request.node_id,
                &request.system_name,
                &request.modules,
                request.start,
                &request.share_settings,
            );
        }
    }
    found
}

/// Send a profile write when the engine is connected; a dropped write cannot
/// be applied, so an unreachable engine simply no-ops.
fn send_profile_query(
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    connected: bool,
    query_id: &str,
    payload: serde_json::Value,
) {
    if !connected {
        return;
    }
    send_engine_query(ws_command_tx, query_id.to_string(), payload.to_string());
    // Refresh immediately after the write. Responses to polls sent before the
    // write are ignored by ws_client while the mutation is pending, so these
    // cannot be mistaken for the new state.
    send_engine_query(ws_command_tx, "module_list".to_string(), "SELECT 1".to_string());
    send_engine_query(ws_command_tx, "profile_list".to_string(), "SELECT 1".to_string());
}

/// The `audit_list` payload for the configured row count. A non-positive value
/// falls back to [`crate::db::DEFAULT_AUDIT_LIMIT`] so the window never asks the
/// engine for zero rows.
fn audit_list_payload(limit: i32) -> String {
    let limit = if limit > 0 { limit } else { crate::db::DEFAULT_AUDIT_LIMIT };
    serde_json::json!({ "limit": limit, "offset": 0 }).to_string()
}

/// Why an approve/reject must be refused, or `None` when it may proceed. Split
/// out so both audit actions share the exact same guard.
fn audit_action_blocked(connected: bool, uuid7: &str) -> Option<&'static str> {
    if !connected {
        return Some("[supervisor] cannot action a held message — engine disconnected");
    }
    if uuid7.is_empty() {
        return Some("[supervisor] no held message selected to review");
    }
    None
}

/// The `node_connect` JSON payload. Optional fields are omitted when empty;
/// `modules` is always sent as an array so the engine never has to guess.
fn node_connect_payload(host: &str, port: u16, name: &str) -> String {
    let mut payload = serde_json::json!({
        "host": host,
        "port": port,
        "start": true,
    });
    if !name.trim().is_empty() {
        payload["name"] = serde_json::json!(name.trim());
    }
    payload.to_string()
}

/// Send a remote-node mutation and immediately ask for a fresh `node_list`,
/// so the panel reflects the change without waiting for the 2s poll.
fn send_node_mutation(
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    query_id: &str,
    payload: serde_json::Value,
) {
    send_engine_query(ws_command_tx, query_id.to_string(), payload.to_string());
    send_engine_query(ws_command_tx, "node_list".to_string(), "SELECT 1".to_string());
}

fn json_string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    let Some(arr) = value.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
            serde_json::Value::Object(_) => ["module_name", "name"]
                .iter()
                .find_map(|k| item.get(*k).and_then(|v| v.as_str()))
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string()),
            _ => None,
        })
        .collect()
}

/// Turn a remote-node mutation response into the panel's status line.
/// Returns `(message, is_error)`.
fn node_control_feedback(
    query_id: &str,
    result: &cockatiel_client::proto::DatabaseQueryResult,
) -> (String, bool) {
    if !result.success {
        let detail = if result.error.is_empty() {
            "no error detail"
        } else {
            result.error.as_str()
        };
        return (format!("{query_id} failed: {detail}"), true);
    }
    let value = serde_json::from_slice::<serde_json::Value>(&result.result_blob).ok();
    match query_id {
        "node_connect" => {
            let Some(v) = value else {
                return ("Connected to remote node".to_string(), false);
            };
            let accepted = v.get("accepted").and_then(|x| x.as_bool()).unwrap_or(true);
            if !accepted {
                let warning = v
                    .get("warning")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.trim().is_empty());
                let msg = match warning {
                    Some(w) => format!("Connection was not accepted: {w}"),
                    None => "Connection was not accepted".to_string(),
                };
                return (msg, true);
            }
            let address = v.get("address").and_then(|x| x.as_str()).unwrap_or("");
            let node_id = v.get("node_id").and_then(|x| x.as_str()).unwrap_or("");
            let label = if !address.trim().is_empty() {
                address.trim()
            } else if !node_id.trim().is_empty() {
                node_id.trim()
            } else {
                "remote node"
            };
            let mut parts: Vec<String> = Vec::new();
            if let Some(online) = v.get("online").and_then(|x| x.as_bool()) {
                parts.push(if online { "online" } else { "offline" }.to_string());
            }
            let placements = json_string_array(v.get("placements"));
            if !placements.is_empty() {
                parts.push(format!("placed: {}", placements.join(", ")));
            }
            let started = json_string_array(v.get("started"));
            if !started.is_empty() {
                parts.push(format!("started: {}", started.join(", ")));
            }
            let mut msg = format!("Connected to {label}");
            if !parts.is_empty() {
                msg.push_str(&format!(" ({})", parts.join(", ")));
            }
            if let Some(warning) = v
                .get("warning")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                msg.push_str(&format!(" — warning: {warning}"));
            }
            (msg, false)
        }
        "node_set_listen" => {
            if let Some(v) = value {
                let bind = v.get("bind_addr").and_then(|x| x.as_str()).unwrap_or("");
                let port = v.get("port").and_then(|x| x.as_u64()).unwrap_or(0);
                let enabled = v.get("enabled").and_then(|x| x.as_bool());
                let mut msg = String::from("Listen address accepted");
                if !bind.is_empty() && port > 0 {
                    msg.push_str(&format!(" ({bind}:{port})"));
                }
                if let Some(enabled) = enabled {
                    msg.push_str(if enabled { " — enabled" } else { " — disabled" });
                }
                return (msg, false);
            }
            ("Listen address accepted".to_string(), false)
        }
        "node_add_modules" => {
            let modules = value
                .as_ref()
                .map(|v| json_string_array(v.get("modules")))
                .unwrap_or_default();
            if modules.is_empty() {
                ("Remote modules added".to_string(), false)
            } else {
                (format!("Remote modules added: {}", modules.join(", ")), false)
            }
        }
        "node_approve" => ("Node approved".to_string(), false),
        "node_deny" => ("Node denied".to_string(), false),
        _ => (format!("{query_id} accepted"), false),
    }
}

/// Send an approve/reject write for `uuid7` and immediately re-fetch the list,
/// so the reviewed row leaves the pane without waiting for the next poll.
fn send_audit_action(
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    query_id: &str,
    uuid7: &str,
    limit: i32,
) {
    send_engine_query(
        ws_command_tx,
        query_id.to_string(),
        serde_json::json!({ "uuid7": uuid7 }).to_string(),
    );
    send_engine_query(ws_command_tx, "audit_list".to_string(), audit_list_payload(limit));
}

// ── removing the engine from the TUI ───────────────────────────────────

/// The key the TUI's own supervisor files the engine process under. The
/// original launch site uses this name, and so must a restart: `drain()` at
/// teardown reaps by that key, so a restart that registers under any other name
/// leaks an orphan.
const ENGINE_PROCESS: &str = "engine";

/// The engine's control-surface shutdown query.
///
/// The engine gates it twice: the caller must be the TUI (`engine_shutdown
/// denied: not the TUI` otherwise) AND its own `config.json` must carry
/// `"shutdown_on_request": true`. That flag DEFAULTS TO FALSE, so a stock
/// engine refuses and keeps running — the refusal is the answer, not a failure.
const ENGINE_SHUTDOWN_QUERY: &str = "engine_shutdown";

/// How long to wait for the shutdown answer before giving up on it.
///
/// The engine answers BEFORE it exits, over a socket that is already open, so a
/// real answer is milliseconds. The window only exists so a silent engine
/// cannot leave the removal half-done (asked, never resolved, engine still
/// there) — the same job the `Disconnected` handler does for the usual way a
/// socket dies, and this covers the ways it does not.
const ENGINE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a module may sit in "starting" before the TUI surfaces a terminal
/// "startup failed" status instead of an eternal spinner. Generous enough for a
/// legitimately slow warm-up (a TTS module fetching a ~70MB model, a cold cargo
/// build) while still catching a module that launched but will never connect.
/// This is a DISPLAY state only: the process is not killed, so a module that
/// eventually connects still promotes to "connected" and clears the failure.
pub const STARTUP_FAILED_AFTER: Duration = Duration::from_secs(5 * 60);

/// How long a module may stay flagged "connected" while the engine STOPS
/// reporting it connected before the TUI treats it as a crash. This catches a
/// WEDGED module: the process is still alive (so `spawn_monitor` never sees an
/// exit) but its loop is blocked and it cannot reconnect, so the engine has
/// dropped its session. A healthy module reconnects within ~1-2s, so 30s is a
/// safe margin; on expiry the existing crash ladder restarts it (with backoff,
/// so there is no tight loop).
pub const STALE_CONNECTED_AFTER: Duration = Duration::from_secs(30);

/// Decide whether a "connected" module whose engine status has dropped off is
/// stale enough to restart. Pure so every branch is unit-testable.
///
/// True ONLY when the run is still marked `"connected"`, the engine is NOT
/// currently reporting it connected, we have a recorded last-seen-connected
/// time, and at least `threshold` has elapsed since then. An absent
/// `last_seen` (a module whose engine entry vanished before we ever recorded a
/// connect) returns false, so the first poll never fires.
fn should_restart_stale(
    run_status: &str,
    engine_connected: bool,
    last_seen: Option<Instant>,
    now: Instant,
    threshold: Duration,
) -> bool {
    run_status == "connected"
        && !engine_connected
        && last_seen.is_some_and(|seen| now.duration_since(seen) >= threshold)
}

/// Decide whether a module stuck in "starting" has exceeded its startup
/// window, and what failure status to show. Pure so it is unit-testable: a
/// module that started before the deadline and is still not connected gets a
/// terminal "startup failed: <reason>" status (the reason is the last error
/// line, or a default), while one within the window stays "starting".
fn startup_failed_status(started_at: Option<Instant>, last_error: &str) -> Option<String> {
    let at = started_at?;
    if Instant::now().duration_since(at) < STARTUP_FAILED_AFTER {
        return None;
    }
    let reason = if last_error.trim().is_empty() {
        "did not connect to the engine in time"
    } else {
        last_error
    };
    Some(format!("startup failed: {reason}"))
}

/// The `sql` payload for the shutdown request.
///
/// Deliberately NOT a `paused`-style flag: the engine decides from its own
/// `shutdown_on_request` and ignores everything else, and a payload shaped like
/// the pause toggle's would read in a log as "and also toggle something". One
/// key saying who asked is the whole payload.
fn engine_shutdown_sql() -> String {
    serde_json::json!({ "source": "tui-remove-engine" }).to_string()
}

/// What the engine's answer to `engine_shutdown` means for the removal.
///
/// All three are NORMAL outcomes, not errors: the engine is a separate process
/// with a policy of its own, and a refusal is that policy being applied, not a
/// failure of the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineRemovalOutcome {
    /// Accepted: the engine answers and then exits, so its socket is about to
    /// close on its own.
    Accepted,
    /// Refused by the engine's OWN `shutdown_on_request` flag. The engine is
    /// STILL RUNNING and will not stop until the operator says it may.
    Disabled(String),
    /// Refused by the engine's caller gate (`not the TUI`), or the answer never
    /// arrived. Nothing was told to exit, so the engine may still be running.
    Denied(String),
}

/// Read one shutdown answer.
///
/// Pure, so all three outcomes are pinned by tests instead of only being
/// reachable by standing up an engine. The refusal is classified on the CONFIG
/// KEY it names rather than on the whole sentence, so a reworded message still
/// lands in the right bucket — and the engine's own wording is what the
/// operator is shown, because the engine is the authority on why it is still
/// running.
pub fn classify_engine_shutdown(result: &cockatiel_client::proto::DatabaseQueryResult) -> EngineRemovalOutcome {
    if result.success {
        return EngineRemovalOutcome::Accepted;
    }
    let reason = if result.error.is_empty() {
        "(no detail)".to_string()
    } else {
        result.error.clone()
    };
    if result.error.contains("shutdown_on_request") {
        EngineRemovalOutcome::Disabled(reason)
    } else {
        EngineRemovalOutcome::Denied(reason)
    }
}

/// The one line the operator gets for a shutdown answer.
///
/// Two rules, both of which come from what an operator can do next. The refusal
/// repeats the ENGINE's own reason and then names the key that would change it,
/// because "it refused" on its own leaves nothing to act on. And every variant
/// says the TUI is forgetting the engine ANYWAY, so nobody is left believing a
/// still-running engine is still supervised (it is not — the client was told to
/// stop dialling) or that a refusal undid the removal (it did not).
fn engine_removal_note(outcome: &EngineRemovalOutcome) -> String {
    match outcome {
        EngineRemovalOutcome::Accepted => "[supervisor] remove engine: the engine accepted — it is answering and then exiting. The TUI is forgetting it either way; start it again by hand, or run the TUI again, to bring it back.".to_string(),
        EngineRemovalOutcome::Disabled(reason) => format!(
            "[supervisor] remove engine: the engine REFUSED ({reason}) — it is STILL RUNNING, because its own config.json does not allow it to be stopped over the wire. Set \"shutdown_on_request\": true there (E on the engine row opens it) to allow this next time. The TUI is forgetting the engine; the process is not."
        ),
        EngineRemovalOutcome::Denied(reason) => format!(
            "[supervisor] remove engine: the engine did not accept the request ({reason}) — nothing was told to exit, so it may still be running. The TUI is forgetting it either way."
        ),
    }
}

/// Whether a shutdown request has been outstanding long enough to give up on.
pub fn removal_deadline_passed(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|d| now >= d)
}

/// The blink phase "tick" at `now`, in 100ms units since the draw loop started.
/// `pause_flash_on` / `prompt_flash_on` are pure functions of this value, so
/// deriving it from wall-clock lets the loop redraw at any cadence and still
/// render the correct phase.
fn elapsed_tick(epoch: Instant, now: Instant) -> u32 {
    (now.saturating_duration_since(epoch).as_millis() / 100) as u32
}

/// Milliseconds until `due` from `now`; zero once already passed.
fn ms_until(now: Instant, due: Instant) -> u64 {
    due.saturating_duration_since(now)
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Number of 100ms ticks until the next blink phase boundary at `tick`. The
/// PAUSED indicator flips every [`AppState::PAUSE_FLASH_TICKS`] and a
/// waiting/prompt marker every [`AppState::PROMPT_FLASH_TICKS`]; the wake must
/// land on whichever comes first so both stay crisp.
fn blink_wake_ticks(tick: u32) -> u32 {
    let pause = crate::app::AppState::PAUSE_FLASH_TICKS;
    let prompt = crate::app::AppState::PROMPT_FLASH_TICKS;
    (pause - tick % pause).min(prompt - tick % prompt)
}

/// Milliseconds the draw loop should sleep before its next periodic wake, given
/// the current time-driven UI state. Events (input / WS / log wake) always
/// interrupt this sleep; it is only the floor for time-driven housekeeping.
///
/// The value is the earliest of: the next blink phase boundary (only while a
/// blink is visible), the watchdog cadence, the RSS sample cadence, the pop-out
/// snapshot broadcast throttle, and the nearest expiring prompt / engine-removal
/// deadline. It is clamped to a small floor (never busy-loop) and a cap (never
/// starve slow housekeeping for too long).
fn next_redraw_delay_ms(
    state: &crate::app::AppState,
    now: Instant,
    tick: u32,
    last_rss_sample: Option<Instant>,
    watchdog_last: Instant,
    last_snapshot_push: Instant,
) -> u64 {
    const TICK_MS: u64 = 100;
    const CAP_MS: u64 = 2_000;
    const FLOOR_MS: u64 = 16;

    let mut next = CAP_MS;

    // A visible blink needs a wake at its next phase boundary so the flash stays
    // crisp (100ms granularity, but only while something is actually blinking).
    if state.blink_active() {
        next = next.min(blink_wake_ticks(tick) as u64 * TICK_MS);
    }

    // Watchdog liveness check (only meaningful while connected).
    if state.connected {
        next = next.min(ms_until(now, watchdog_last + Duration::from_secs(1)));
    }

    // RSS sampling. `None` = sample immediately on the first wake.
    next = next.min(match last_rss_sample {
        None => 0,
        Some(r) => ms_until(now, r + Duration::from_secs(2)),
    });

    // Detached pop-out snapshot broadcast throttle.
    if !state.popped_out.is_empty() {
        next = next.min(ms_until(now, last_snapshot_push + Duration::from_millis(400)));
    }

    // Nearest expiring prompt and engine-removal deadline.
    for p in &state.pending_prompt {
        next = next.min(ms_until(now, p.deadline));
    }
    if let Some(deadline) = state.pending_engine_removal {
        next = next.min(ms_until(now, deadline));
    }

    next.clamp(FLOOR_MS, CAP_MS)
}

#[cfg(test)]
mod redraw_deadline_tests {
    use super::*;

    #[test]
    fn elapsed_tick_maps_wall_clock_to_hundred_ms_units() {
        let epoch = Instant::now();
        assert_eq!(elapsed_tick(epoch, epoch), 0);
        assert_eq!(
            elapsed_tick(epoch, epoch + Duration::from_millis(149)),
            1,
            "149ms is one full 100ms unit"
        );
        assert_eq!(
            elapsed_tick(epoch, epoch + Duration::from_millis(1000)),
            10
        );
    }

    #[test]
    fn ms_until_is_saturating() {
        let now = Instant::now();
        assert_eq!(ms_until(now, now + Duration::from_secs(2)), 2000);
        assert_eq!(ms_until(now, now), 0);
        assert_eq!(ms_until(now, now - Duration::from_secs(5)), 0);
    }

    #[test]
    fn blink_wake_ticks_lands_on_the_next_phase_boundary() {
        // The two periods are 6 (PAUSED) and 5 (prompt); the wake must be the
        // smaller of the two remaining distances, and always >= 1.
        let p = crate::app::AppState::PAUSE_FLASH_TICKS;
        let q = crate::app::AppState::PROMPT_FLASH_TICKS;
        for tick in 0..60u32 {
            let want = (p - tick % p).min(q - tick % q);
            assert_eq!(blink_wake_ticks(tick), want, "tick {tick}");
            assert!(blink_wake_ticks(tick) >= 1);
        }
        // At a shared boundary (0) both phase functions are about to flip at
        // their own cadence; the wake must be the shorter period.
        assert_eq!(blink_wake_ticks(0), q.min(p));
    }

    /// An `AppState` with nothing blinking, disconnected, and no prompts, so a
    /// deadline test starts from a clean idle.
    fn idle_state() -> crate::app::AppState {
        let mut s = crate::app::AppState::new(
            crate::colors::default_colors(),
            crate::hotkeys::default_hotkeys(),
        );
        s.stats.pipeline_paused = false;
        s.connected = false;
        s.pending_prompt.clear();
        s
    }

    #[test]
    fn idle_deadline_settles_on_the_cap_not_a_busy_loop() {
        let now = Instant::now();
        let state = idle_state();
        let delay = next_redraw_delay_ms(&state, now, 0, Some(now), now, now);
        assert_eq!(delay, 2000, "a fully idle TUI should sleep the full cap");
    }

    #[test]
    fn a_visible_blink_drives_a_short_deadline() {
        let now = Instant::now();
        let mut state = idle_state();
        state.stats.pipeline_paused = true; // PAUSED indicator blinks
        // Even at a tick far from any boundary the wake lands within one phase.
        for tick in [0u32, 1, 4, 59] {
            let delay = next_redraw_delay_ms(&state, now, tick, Some(now), now, now);
            assert!(
                delay <= 500,
                "blinking must wake within one blink phase, got {delay}ms at tick {tick}"
            );
            assert!(delay >= 16);
        }
    }
}
///
/// The wait is the whole point. Firing the query and immediately dropping the
/// connection would be indistinguishable from an engine that ignored it, and
/// the three answers (accepted / refused by config / denied by the gate) are
/// three different things the operator has to be told.
fn begin_engine_removal(state: &mut AppState, ws_command_tx: &mpsc::UnboundedSender<WsCommand>) {
    if state.stats.engine_removed {
        supervisor_log(state, "[supervisor] remove engine: this TUI has already forgotten its engine");
        return;
    }
    if state.pending_engine_removal.is_some() {
        supervisor_log(state, "[supervisor] remove engine: still waiting for the engine's answer to the last request");
        return;
    }
    if !state.connected {
        // Nothing to ask, so nothing to wait for. The engine is unreachable
        // (it was never there, or it is already down) and the removal is just
        // the forgetting — reported as a refusal so the operator still learns
        // that nothing was asked of a running process.
        finish_engine_removal(
            state,
            ws_command_tx,
            EngineRemovalOutcome::Denied("not connected to an engine, so there was nothing to ask".to_string()),
        );
        return;
    }
    send_engine_query(
        ws_command_tx,
        ENGINE_SHUTDOWN_QUERY.to_string(),
        engine_shutdown_sql(),
    );
    state.pending_engine_removal = Some(Instant::now() + ENGINE_SHUTDOWN_TIMEOUT);
    supervisor_log(state, "[supervisor] remove engine: asked the engine to shut down — waiting for its answer");
}

/// Step two: report what the engine said, stop the client, forget the engine.
///
/// In exactly that order, because the operator's log line is the only record
/// of a refusal and it has to be written before the connection that carried it
/// goes away.
///
/// NOTHING here touches the engine's `config.json` or `.env`. "Remove the
/// engine" means THIS TUI stops pretending it has one — it is not the
/// destructive `DeleteModule` sitting one key away, whose whole job is to
/// destroy a module's registration. The operator's settings are still there, the
/// config editor still points at that directory (it is how they read
/// `shutdown_on_request` and change it), and the supervised child stays in the
/// process table so TUI teardown reaps it instead of leaking an orphan. The
/// `X` key is the one that invites the wrong reading, which is exactly why this
/// comment is here.
fn finish_engine_removal(
    state: &mut AppState,
    ws_command_tx: &mpsc::UnboundedSender<WsCommand>,
    outcome: EngineRemovalOutcome,
) {
    supervisor_log(state, engine_removal_note(&outcome));
    // The stop switch, for the client task's next check...
    state.detach_engine();
    // ...and the command that closes the socket now instead of leaving it open
    // for the rest of the reconnect backoff.
    let _ = ws_command_tx.send(WsCommand::Disconnect);
    state.connected = false;
    state.stats.forget_engine();
}

// ── restarting the engine ──────────────────────────────────────────────

/// Outcomes of an engine `start` (`S`) from the engine row. Like
/// [`RestartOutcome`], the refusals are distinct: `Removed` is "the TUI has no
/// engine", `AlreadySupervised` is "the TUI already owns one", and
/// `AlreadyRunning` is "somebody's engine is on the port".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStartOutcome {
    /// The engine was removed from this TUI. Relaunching under it would recreate
    /// the orphan the removal exists to prevent.
    Removed,
    /// A supervised child is already registered under [`ENGINE_PROCESS`].
    /// `resumed` is whether the pipeline was paused and start should re-open it.
    AlreadySupervised { resumed: bool },
    /// No child, but something already answers on the configured port — connect
    /// to it rather than starting a second engine. `resumed` as above.
    AlreadyRunning { resumed: bool },
    /// Launched and registered under [`ENGINE_PROCESS`]. A fresh engine boots
    /// paused (`start_paused` defaults true), and the operator pressed "start",
    /// so the pipeline is always resumed.
    Launched { pid: u32 },
    /// The launch failed; nothing is registered.
    Failed { error: String },
}

impl EngineStartOutcome {
    /// Whether the caller must send the resume query (`pipeline_set_paused`
    /// with `{"paused": false}`) after this outcome.
    ///
    /// "Start the engine" from the operator's seat means "make it run", and a
    /// running-but-paused engine is precisely the trap of pressing `S` and
    /// getting "already listening" while nothing moves. So every way this
    /// outcome ends with the engine available re-opens the pipeline; only a
    /// refusal or a failed launch does not.
    fn resume_pipeline(&self) -> bool {
        match self {
            EngineStartOutcome::Removed | EngineStartOutcome::Failed { .. } => false,
            EngineStartOutcome::AlreadySupervised { resumed }
            | EngineStartOutcome::AlreadyRunning { resumed } => *resumed,
            EngineStartOutcome::Launched { .. } => true,
        }
    }
}

/// Outcomes of an engine `stop` (`x`) from the engine row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStopOutcome {
    /// Already removed from this TUI; nothing to stop.
    Removed,
    /// No supervised child. The TUI does not own this engine, so it must not
    /// kill it — the same boundary `RestartOutcome::NotSupervised` draws.
    NotSupervised,
    /// The supervised child was killed.
    Stopped { pid: u32 },
}

/// Launch and supervise the engine, if it is not already running. This is the
/// `S` (start) key on the engine row, mirroring the startup launch site.
///
/// `spawn` and `probe` are injected (`FnOnce`/`Fn`, because a `Child` is not
/// `Copy` and the port probe is a real socket call) so the decision sequence is
/// testable without an engine binary or a real port, exactly like
/// [`restart_engine`]. Production passes `supervisor::launch_engine` and the
/// startup's own TCP probe.
fn start_engine(
    state: &AppState,
    supervisor: &mut supervisor::ProcessTable,
    spawn: impl FnOnce() -> Result<std::process::Child, String>,
    already_up: impl Fn() -> bool,
) -> EngineStartOutcome {
    if state.stats.engine_removed {
        return EngineStartOutcome::Removed;
    }
    if supervisor.contains_key(ENGINE_PROCESS) {
        return EngineStartOutcome::AlreadySupervised { resumed: state.stats.pipeline_paused };
    }
    // Same probe the startup launch site uses: is somebody's engine already
    // listening on the configured port? If so we do not start a second one —
    // we just connect to the one that is there (the client reconnects on its
    // own backoff).
    if already_up() {
        return EngineStartOutcome::AlreadyRunning { resumed: state.stats.pipeline_paused };
    }
    match spawn() {
        Ok(child) => {
            let pid = child.id();
            supervisor.insert(
                ENGINE_PROCESS.to_string(),
                Arc::new(Mutex::new(supervisor::ManagedProcess {
                    child,
                    terminal_window: None,
                    terminal_pidfile: None,
                })),
            );
            EngineStartOutcome::Launched { pid }
        }
        Err(error) => EngineStartOutcome::Failed { error },
    }
}

/// The operator-facing line for a start attempt.
fn engine_start_note(outcome: &EngineStartOutcome) -> String {
    match outcome {
        EngineStartOutcome::Removed => "[supervisor] start engine: the engine was removed from this TUI, so it will not be relaunched under it — E opens its config, and running the TUI again brings it back".to_string(),
        EngineStartOutcome::AlreadySupervised { resumed } => {
            if *resumed {
                "[supervisor] start engine: already running under this TUI — the pipeline was paused, resuming it".to_string()
            } else {
                "[supervisor] start engine: already running under this TUI — the pipeline is open".to_string()
            }
        }
        EngineStartOutcome::AlreadyRunning { resumed } => {
            if *resumed {
                "[supervisor] start engine: an engine is already listening on the configured port — the pipeline was paused, resuming it".to_string()
            } else {
                "[supervisor] start engine: an engine is already listening on the configured port — the pipeline is open, connecting".to_string()
            }
        }
        EngineStartOutcome::Launched { pid } => format!("[supervisor] start engine: launched (pid {pid}) — resuming the pipeline"),
        EngineStartOutcome::Failed { error } => format!("[supervisor] start engine: failed to launch ({error}) — its config is untouched, so fix the engine and try again"),
    }
}

/// Stop the supervised engine process. This is the `x` (stop) key on the engine
/// row — the same kill path modules use, on the engine's process.
fn stop_engine(
    state: &AppState,
    supervisor: &mut supervisor::ProcessTable,
) -> EngineStopOutcome {
    if state.stats.engine_removed {
        return EngineStopOutcome::Removed;
    }
    let Some(proc) = supervisor.remove(ENGINE_PROCESS) else {
        return EngineStopOutcome::NotSupervised;
    };
    let mut proc = proc.lock().unwrap();
    let pid = proc.pid();
    proc.kill();
    EngineStopOutcome::Stopped { pid }
}

/// The operator-facing line for a stop attempt. Says whether anything was
/// actually killed, so "stopped" is never a lie about a process the TUI does
/// not own.
fn engine_stop_note(outcome: &EngineStopOutcome) -> String {
    match outcome {
        EngineStopOutcome::Removed => "[supervisor] stop engine: the engine was already removed from this TUI — nothing to stop".to_string(),
        EngineStopOutcome::NotSupervised => "[supervisor] stop engine: the TUI did not launch this engine, so it will not kill it — stop it where you started it".to_string(),
        EngineStopOutcome::Stopped { pid } => format!("[supervisor] stop engine: killed the engine process (pid {pid})"),
    }
}

/// What a restart attempt actually did.
///
/// Data rather than a log line so every branch is reachable from a test, and so
/// the two refusals cannot be confused with each other: `Removed` is "the TUI
/// has no engine" and `NotSupervised` is "the TUI has an engine it does not own".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOutcome {
    /// The engine was removed from this TUI. Nothing to restart, and launching
    /// one here would create precisely the orphan the removal exists to prevent
    /// — the client was told never to reconnect, so a fresh engine would have
    /// nobody to talk to and nothing would reap it until the TUI exited.
    Removed,
    /// No supervised child. The TUI did not launch this engine (it was already
    /// running, or the TUI was started `--no-engine`), so it has no business
    /// killing a process it does not own.
    NotSupervised,
    /// The old child was killed and a new one is registered under
    /// [`ENGINE_PROCESS`].
    Relaunched { old_pid: u32, pid: u32 },
    /// The old child is gone and the new one would not start.
    Failed { old_pid: u32, error: String },
}

/// Restart the supervised engine: kill the tracked child, launch a new one,
/// re-register it, and let the websocket client reconnect by itself.
///
/// `spawn` is the relaunch, injected (`FnOnce`, because a `Child` cannot be
/// cloned or handed out twice) so the sequence can be tested without starting a
/// real engine — the part that is NOT unit-testable is `Command::spawn` itself,
/// and the part that carries the risk is the order and the re-registration,
/// which is exactly what this tests.
///
/// The reconnect is deliberately NOT here: the client task is still running (a
/// restart never detaches it) and retries on its own backoff, which is the same
/// path an engine crash already takes. Reimplementing it would be a second
/// mechanism for one job.
fn restart_engine(
    state: &AppState,
    supervisor: &mut supervisor::ProcessTable,
    // Taken by value, not by reference: a `Child` is not `Copy`, so a launcher
    // can only be run once, and `FnOnce` is what says so.
    spawn: impl FnOnce() -> Result<std::process::Child, String>,
) -> RestartOutcome {
    if state.stats.engine_removed {
        return RestartOutcome::Removed;
    }
    let Some(old) = supervisor.remove(ENGINE_PROCESS) else {
        return RestartOutcome::NotSupervised;
    };
    // Kill BEFORE launching: the new engine has to bind the same port, and a
    // TERM→KILL group kill is exactly what the original launch's teardown uses.
    let old_pid = {
        let mut proc = old.lock().unwrap();
        let pid = proc.pid();
        proc.kill();
        pid
    };
    match spawn() {
        Ok(child) => {
            let pid = child.id();
            // Same key the original launch registers under, so `drain()` at
            // teardown still finds it. A restart that forgets this is how a
            // restart becomes an orphan.
            supervisor.insert(
                ENGINE_PROCESS.to_string(),
                Arc::new(Mutex::new(supervisor::ManagedProcess {
                    child,
                    terminal_window: None,
                    terminal_pidfile: None,
                })),
            );
            RestartOutcome::Relaunched { old_pid, pid }
        }
        Err(error) => {
            // The old engine is already dead and the new one never started, so
            // the table is now empty: the TUI supervises nothing, which is the
            // truth, and a later restart press will report `NotSupervised`
            // rather than pretend it is supervising a dead child.
            RestartOutcome::Failed { old_pid, error }
        }
    }
}

/// The operator-facing line for a restart attempt. Says what happened to the
/// OLD process too — a restart that silently leaves the old one running (or
/// silently fails to stop it) is the failure mode the operator cannot see.
fn restart_note(outcome: &RestartOutcome) -> String {
    match outcome {
        RestartOutcome::Removed => "[supervisor] restart engine: the engine was removed from this TUI, so there is nothing to restart — E opens its config, and running the TUI again brings it back".to_string(),
        RestartOutcome::NotSupervised => "[supervisor] restart engine: the TUI did not launch this engine, so it will not kill it — stop it where you started it, or start the TUI without --no-engine to have it supervise one".to_string(),
        RestartOutcome::Relaunched { old_pid, pid } => format!(
            "[supervisor] restart engine: killed the old engine (pid {old_pid}) and launched a new one (pid {pid}) — reconnecting"
        ),
        RestartOutcome::Failed { old_pid, error } => format!(
            "[supervisor] restart engine: killed the old engine (pid {old_pid}) and the new one would not start ({error}) — its config is untouched, so fix the engine and start it by hand"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_metrics_pane_requests_the_selected_series() {
        use crate::bsp::ViewType;
        let mut state = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        state.tree = crate::bsp::tree_with_window(
            ViewType::Metrics,
            crate::bsp::make_window(ViewType::Metrics),
        );
        state.stats.metrics = vec![
            crate::db::MetricInfo {
                metric: "cpu".into(),
                sources: vec!["engine".into()],
                samples: 10,
                latest: 1.0,
                latest_ms: 0,
            },
            crate::db::MetricInfo {
                metric: "ram".into(),
                sources: vec!["engine".into()],
                samples: 20,
                latest: 2.0,
                latest_ms: 0,
            },
        ];
        state.stats.metrics_selected = 0;
        state.stats.metrics_window = crate::db::ChartTime::Secs(3600);

        let series = |set: &[(String, String)]| {
            set.iter()
                .find(|(k, _)| k == "stats_chart")
                .map(|(_, v)| serde_json::from_str::<serde_json::Value>(v).unwrap())
        };

        let first = series(&poll_set_for(&state)).expect("the metrics pane polls stats_chart");
        assert_eq!(first["metric"], "cpu");
        assert_eq!(first["window_secs"], 3600);

        state.stats.metrics_selected = 1;
        let second = series(&poll_set_for(&state)).unwrap();
        assert_eq!(second["metric"], "ram", "selection change re-targets the series");
        assert_ne!(second, first);

        state.stats.metrics_refresh = 1;
        let third = series(&poll_set_for(&state)).unwrap();
        assert_ne!(third, second, "refresh re-fires the series query");
        assert_eq!(third["refresh"], 1);
    }

    #[test]
    fn heavy_stats_query_is_gated_on_views_that_render_it() {
        use crate::bsp::ViewType;
        let mut state = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let ids = |state: &AppState| -> Vec<String> {
            poll_set_for(state).into_iter().map(|(k, _)| k).collect()
        };
        // A view that renders none of the aggregates only pays for the light
        // status queries.
        state.tree = crate::bsp::single_tree(ViewType::Logs);
        let ids_without_stats = ids(&state);
        assert!(!ids_without_stats.contains(&"stats".to_string()), "{:?}", ids_without_stats);
        for needed in ["module_list", "profile_list", "db_status", "stream_live"] {
            assert!(ids_without_stats.contains(&needed.to_string()), "missing {needed}: {:?}", ids_without_stats);
        }
        // Each view that draws the aggregate pulls it back in.
        for view in [ViewType::EngineGraph, ViewType::ModuleManager, ViewType::CockatielInfo] {
            state.tree = crate::bsp::single_tree(view);
            assert!(ids(&state).contains(&"stats".to_string()), "{view:?} needs stats");
        }
        // A detached surface counts as open too.
        state.tree = crate::bsp::single_tree(ViewType::Logs);
        state.popped_out.insert("chart".into());
        assert!(ids(&state).contains(&"stats".to_string()), "a detached chart needs stats");
        state.popped_out.clear();
        state.tree = crate::bsp::single_tree(ViewType::Metrics);
        assert!(!ids(&state).contains(&"stats".to_string()), "metrics uses its own series query");
    }

    #[test]
    fn module_rescan_cadence_is_disabled_at_zero() {
        assert_eq!(module_rescan_interval(0), None);
        assert_eq!(module_rescan_interval(5), Some(Duration::from_secs(5)));
        assert_eq!(module_rescan_interval(1), Some(Duration::from_secs(1)));
    }

    #[test]
    fn strips_ansi_and_carriage_returns() {
        // CSI color sequence.
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m"), "red");
        // OSC (hyperlink) sequence up to BEL.
        assert_eq!(strip_ansi("\u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{7}"), "link");
        // Cargo-style progress with \r and inline escapes.
        assert_eq!(strip_ansi("\u{1b}[2K\u{1b}[1GCompiling foo\rFinished"), "Compiling fooFinished");
        // Bare ESC.
        assert_eq!(strip_ansi("a\u{1b}Kb"), "ab");
    }

    #[test]
    fn benign_warnings_are_not_errors() {
        // A WARN that merely contains the word "error" must not badge the
        // module as errored (the YouTube adapter's startup line, which fires on
        // every launch with a working REST fallback).
        assert!(!line_indicates_error(
            "2026-10-18T16:56:14Z  WARN youtube_adapter_rs: YouTube gRPC transport unavailable (transport error); continuing with REST API"
        ));
        assert!(!line_indicates_error(
            "WARN banned_words: risk model reported 0 errors"
        ));
        assert!(!line_indicates_error("INFO scanning for active streams"));
    }

    #[test]
    fn genuine_errors_are_detected() {
        // Tracing errors carry the uppercase ERROR level token.
        assert!(line_indicates_error(
            "2026-10-18T09:03:04Z ERROR youtube_adapter_rs: Error polling chat: timed out"
        ));
        // Plain-printed markers.
        assert!(line_indicates_error("error: could not bind port 8080"));
        assert!(line_indicates_error("error sending request for url"));
        assert!(line_indicates_error("thread 'main' panicked at src/main.rs:1"));
        assert!(line_indicates_error("Failed to fetch stream abc"));
        assert!(line_indicates_error("Rejected: user denied module 'x'"));
    }

    #[test]
    fn user_query_dispatches_send_query() {
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        send_engine_query(
            &tx,
            "userdb_get_user".to_string(),
            r#"{"uuid7":"u1"}"#.to_string(),
        );
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => {
                assert_eq!(query_id, "userdb_get_user");
                assert_eq!(sql, r#"{"uuid7":"u1"}"#);
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    /// The engine's build identity is fixed for the life of a connection, so
    /// it is asked exactly once on connect — never from the recurring poll —
    /// and a forgotten engine is asked nothing at all.
    #[test]
    fn connecting_asks_for_engine_info_once_but_a_forgotten_engine_does_not() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let (btx, _brx) = broadcast::channel::<WsEvent>(4);

        handle_ws_event(WsEvent::Connected, &mut s, &tx, &btx);
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => {
                assert_eq!(query_id, "engine_info");
                assert_eq!(sql, "SELECT 1");
            }
            other => panic!("Connected must ask for engine_info, got: {:?}", other),
        }
        assert!(rx.try_recv().is_err(), "the identity read is one-shot");

        // A second connect (reconnect) asks again: the version belongs to the
        // connection, which may now be a different engine build.
        handle_ws_event(WsEvent::Connected, &mut s, &tx, &btx);
        assert!(matches!(
            rx.try_recv(),
            Ok(WsCommand::SendQuery { query_id, .. }) if query_id == "engine_info"
        ));

        // Once the operator forgets the engine, its events are dropped before
        // anything can be sent back to it.
        let mut forgotten = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        forgotten.detach_engine();
        handle_ws_event(WsEvent::Connected, &mut forgotten, &tx, &btx);
        assert!(rx.try_recv().is_err(), "a forgotten engine must not be asked");
    }

    #[test]
    fn a_stats_update_does_not_reset_the_operators_chart_window() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.stats.chart_time = crate::db::ChartTime::Secs(5 * 60);
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        let (btx, _brx) = broadcast::channel::<WsEvent>(4);
        // The client's own stats struct starts at the 16h default; replacing
        // the UI's stats wholesale must not undo the operator's keypress.
        handle_ws_event(
            WsEvent::StatsUpdate(crate::db::GlobalStats::default()),
            &mut s,
            &tx,
            &btx,
        );
        assert_eq!(s.stats.chart_time, crate::db::ChartTime::Secs(5 * 60));
    }

    #[test]
    fn keyboard_resize_arrows_map_to_signed_deltas() {
        assert_eq!(keyboard_resize_delta(KeyCode::Left), Some(-0.02));
        assert_eq!(keyboard_resize_delta(KeyCode::Up), Some(-0.02));
        assert_eq!(keyboard_resize_delta(KeyCode::Right), Some(0.02));
        assert_eq!(keyboard_resize_delta(KeyCode::Down), Some(0.02));
        assert_eq!(keyboard_resize_delta(KeyCode::Char('x')), None);
    }

    #[test]
    fn user_query_is_dispatchable() {
        assert!(is_dispatchable(&Action::UserQuery(
            "userdb_list_users".to_string(),
            String::new(),
        )));
    }

    #[test]
    fn fill_window_action_preserves_popout_payload() {
        let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
        let state = AppState::new(colors, crate::hotkeys::default_hotkeys());
        let a = fill_window_action(&state, "modules", Action::PopOut("users".to_string()));
        assert_eq!(a, Action::PopOut("users".to_string()));
        // An empty payload still pops out the current window (per-window `W`).
        let b = fill_window_action(&state, "modules", Action::PopOut(String::new()));
        assert_eq!(b, Action::PopOut("modules".to_string()));
    }

    /// The engine is a real, selectable row in the modules window, and it is not
    /// a module. The per-module keys must therefore do NOTHING there rather
    /// than fall through to the app's "first known module" fallback — an
    /// unguarded `x` there would kill a module nobody selected. `EditConfig` is
    /// the deliberate exception: the engine has its own config to open.
    #[test]
    fn per_module_actions_are_refused_on_the_engine_row() {
        use crate::app::WindowId;
        use crate::windows::ModulesWindow;

        let state_with = |selected: usize| {
            let mut s = AppState::new(
                crate::colors::load_colors(&std::path::PathBuf::from("")),
                crate::hotkeys::default_hotkeys(),
            );
            let mut win = ModulesWindow::new();
            win.selected = selected;
            s.tree = crate::bsp::tree_with_window(crate::bsp::ViewType::ModuleManager, Box::new(win));
            s.active_window = WindowId::Modules;
            s.stats.module_entries = (0..2)
                .map(|i| crate::db::ModuleStatus {
                    name: format!("m{}", i),
                    description: String::new(),
                    status: "connected".into(),
                    position: "preprocess".into(),
                    credentials: Vec::new(),
                    credential_values: Default::default(),
                    config_complete: true,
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
                })
                .collect();
            s
        };

        // Row ENGINE_ROW is the engine (row 0 is the [ENGINE] header above it).
        let engine = state_with(1);
        assert!(!focused_selection_is_module(&engine));
        // The module-only actions are refused on the engine row.
        for a in [
            Action::DeleteModule(String::new()),
            Action::ToggleAutostart(String::new()),
            Action::DuplicateModule(String::new()),
            Action::ClearModuleConfig(String::new()),
            Action::EditCredentials(String::new()),
            Action::RunTests,
        ] {
            assert!(is_module_scoped(&a), "{:?} should be module-scoped", a);
            assert!(
                is_module_scoped(&a) && !focused_selection_is_module(&engine),
                "{:?} must be refused with the engine row selected",
                a
            );
        }
        // Start and stop are NOT module-scoped: the engine row reuses the
        // standard `S`/`x` keys to launch/kill the ENGINE process, so the
        // module-scope refusal must not block them. The dispatcher redirects
        // them when the engine row is selected (covered elsewhere).
        assert!(!is_module_scoped(&Action::StartModule(String::new())));
        assert!(!is_module_scoped(&Action::StopModule(String::new())));
        // The two that are NOT refused: the edit key (the engine has a config)
        // and the global pause toggle (it is engine-scoped, not module-scoped).
        assert!(!is_module_scoped(&Action::EditConfig(String::new())));
        assert!(!is_module_scoped(&Action::TogglePipelinePause));
        assert!(is_dispatchable(&Action::EditConfig(String::new())));
        assert!(is_dispatchable(&Action::TogglePipelinePause));

        // A module row is a module again, so every one of them is allowed. With two
        // pre-process modules and every group header always present, the first one
        // sits at row 4 ([ENGINE] header, engine, [ADAPTERS], [PRE-PROCESS], m0).
        let module = state_with(4);
        assert!(focused_selection_is_module(&module));
        assert!(!is_module_scoped(&Action::StopModule(String::new()))
            || focused_selection_is_module(&module));
        assert_eq!(selected_module_name(&module), "m0");

        // A window with no module selection of its own (the log, the chart)
        // keeps the historical behaviour of acting on the first known module.
        let mut other = state_with(0);
        other.tree = crate::bsp::single_tree(crate::bsp::ViewType::Logs);
        other.active_window = WindowId::Log;
        assert!(focused_selection_is_module(&other));
    }

    /// `autostart_module_names` reads `autostart` from each plugin's raw
    /// manifest (not the parsed struct), so a missing flag or unreadable
    /// manifest is treated as not-autostart. This is the one-click-start
    /// pick list.
    #[test]
    fn autostart_picks_only_manifests_that_say_true() {
        use crate::plugins::MANIFEST_FILENAME;
        use crate::plugins::ModuleManifest;

        fn plugin(name: &str, dir: std::path::PathBuf) -> crate::plugins::Plugin {
            crate::plugins::Plugin {
                manifest: ModuleManifest {
                    name: name.to_string(),
                    description: String::new(),
                    version: String::new(),
                    kind: String::new(),
                    capabilities: String::new(),
                    root_file: String::new(),
                    launch_command: String::new(),
                    command_flags: Vec::new(),
                    terminal: false,
                    credentials: Vec::new(),
                    binary: Default::default(),
                    build_command: None,
                    build_flags: Vec::new(),
                    price: 0,
                    min_rank: 0.0,
                    authority: crate::plugins::default_authority(),
                },
                directory: dir,
            }
        }

        let tmp = std::env::temp_dir().join(format!("ck-autostart-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();

        // Three module dirs: one autostart:true, one autostart:false, one with
        // no autostart key at all.
        let on_dir = tmp.join("on");
        std::fs::create_dir_all(&on_dir).unwrap();
        std::fs::write(on_dir.join(MANIFEST_FILENAME), r#"{"name":"on","autostart":true}"#).unwrap();

        let off_dir = tmp.join("off");
        std::fs::create_dir_all(&off_dir).unwrap();
        std::fs::write(off_dir.join(MANIFEST_FILENAME), r#"{"name":"off","autostart":false}"#).unwrap();

        let unset_dir = tmp.join("unset");
        std::fs::create_dir_all(&unset_dir).unwrap();
        std::fs::write(unset_dir.join(MANIFEST_FILENAME), r#"{"name":"unset"}"#).unwrap();

        let plugins = vec![
            plugin("on", on_dir),
            plugin("off", off_dir),
            plugin("unset", unset_dir),
        ];
        assert_eq!(autostart_module_names(&plugins), vec!["on".to_string()]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// End-to-end through the real dispatch: `E` with the engine row selected
    /// opens the ENGINE's config, not a module's. The engine is not a plugin,
    /// so `plugins` is empty here — which is exactly the case that used to
    /// open nothing at all.
    #[test]
    fn the_edit_key_opens_the_engine_config_end_to_end() {
        use crate::app::WindowId;
        use crate::windows::ModulesWindow;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut s = AppState::new(
                crate::colors::load_colors(&std::path::PathBuf::from("")),
                crate::hotkeys::default_hotkeys(),
            );
            s.tree = crate::bsp::single_tree(crate::bsp::ViewType::ModuleManager);
            s.active_window = WindowId::Modules;
            s.stats.module_entries = vec![crate::db::ModuleStatus {
                name: "m0".into(),
                description: String::new(),
                status: "connected".into(),
                position: "preprocess".into(),
                credentials: Vec::new(),
                credential_values: Default::default(),
                config_complete: true,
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
            }];

            // Filled in by `fill_window_action` for a real keypress. With the
            // engine row selected it resolves to the fallback name, which this
            // path must ignore in favour of the window's own answer.
            let action = fill_window_action(&s, "modules", Action::EditConfig(String::new()));
            let mut supervisor: supervisor::ProcessTable = Default::default();
            let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
            let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();

            dispatch_action(
                &mut s,
                action,
                &mut supervisor,
                &mut plugins,
                0,
                &tx,
                "127.0.0.1:1".parse().unwrap(),
                "",
            )
            .await
            .unwrap();

            assert_eq!(s.active_window, WindowId::Modules);
            let window = s.get_window_mut(WindowId::Modules).expect("modules window");
            assert!(window.in_editor(), "the edit key must open the config editor");
        });
    }

    /// `E` on a remote module alias: the alias is absent from the local plugin
    /// list but present in the engine's module_list, so the module editor opens
    /// against the alias's data dir (where its config.json/.env live).
    #[test]
    fn the_edit_key_opens_remote_alias_config_from_the_module_data_dir() {
        use crate::app::WindowId;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut s = AppState::new(
                crate::colors::load_colors(&std::path::PathBuf::from("")),
                crate::hotkeys::default_hotkeys(),
            );
            s.tree = crate::bsp::single_tree(crate::bsp::ViewType::ModuleManager);
            s.active_window = WindowId::Modules;
            let alias = format!("remote-alias-{}", uuid::Uuid::now_v7());
            let mut module = status_module(&alias, true, Vec::new());
            module.status = "connected".into();
            s.stats.module_entries = vec![module];
            let data_dir = crate::paths::module_data_dir(&alias);
            {
                let stats = s.stats.clone();
                let window = s.get_window_mut(WindowId::Modules).unwrap();
                window.select_module_name(&alias, &stats);
            }
            let mut supervisor: supervisor::ProcessTable = Default::default();
            let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
            let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();

            dispatch_action(
                &mut s,
                Action::EditConfig(alias.clone()),
                &mut supervisor,
                &mut plugins,
                0,
                &tx,
                "127.0.0.1:1".parse().unwrap(),
                "",
            )
            .await
            .unwrap();

            let window = s.get_window_mut(WindowId::Modules).expect("modules window");
            assert!(window.in_editor(), "remote alias must open the config editor");
            assert_eq!(window.editing_dir(), Some(data_dir.as_path()));
            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    #[test]
    fn the_edit_key_refuses_a_name_absent_from_plugins_and_stats() {
        use crate::app::WindowId;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut s = AppState::new(
                crate::colors::load_colors(&std::path::PathBuf::from("")),
                crate::hotkeys::default_hotkeys(),
            );
            s.tree = crate::bsp::single_tree(crate::bsp::ViewType::ModuleManager);
            s.active_window = WindowId::Modules;
            let mut module = status_module("m0", true, Vec::new());
            module.status = "connected".into();
            s.stats.module_entries = vec![module];
            {
                let stats = s.stats.clone();
                let window = s.get_window_mut(WindowId::Modules).unwrap();
                window.select_module_name("m0", &stats);
            }
            let mut supervisor: supervisor::ProcessTable = Default::default();
            let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
            let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();

            dispatch_action(
                &mut s,
                Action::EditConfig("absent-module".into()),
                &mut supervisor,
                &mut plugins,
                0,
                &tx,
                "127.0.0.1:1".parse().unwrap(),
                "",
            )
            .await
            .unwrap();

            let window = s.get_window_mut(WindowId::Modules).expect("modules window");
            assert!(!window.in_editor(), "absent module must not open an editor");
        });
    }

    #[test]
    fn the_pause_toggle_sends_the_negation_of_the_current_state() {        // Believed running → ask for a pause. Believed paused → ask for a
        // resume. The toggle is the operator's intent, so the payload must be
        // the inverse of what we last knew, never a hardcoded direction.
        for (known_paused, expected) in [(false, "true"), (true, "false")] {
            let sql = pipeline_pause_toggle_sql(known_paused);
            let parsed: serde_json::Value = serde_json::from_str(&sql).expect("valid json payload");
            assert_eq!(parsed["paused"], serde_json::json!(expected == "true"), "sql: {}", sql);
            assert_eq!(
                parsed.as_object().unwrap().len(),
                1,
                "the payload carries only the flag: {}",
                sql
            );
        }
        // Exactly the two wire forms the engine parses.
        assert_eq!(pipeline_pause_toggle_sql(false), r#"{"paused":true}"#);
        assert_eq!(pipeline_pause_toggle_sql(true), r#"{"paused":false}"#);
    }

    #[test]
    fn the_pause_toggle_travels_as_a_pipeline_set_paused_query() {
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        send_engine_query(&tx, "pipeline_set_paused".to_string(), pipeline_pause_toggle_sql(true));
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => {
                assert_eq!(query_id, "pipeline_set_paused");
                let parsed: serde_json::Value = serde_json::from_str(&sql).unwrap();
                assert_eq!(parsed["paused"], false);
            }
            other => panic!("unexpected: {:?}", other),
        }
        assert!(is_dispatchable(&Action::TogglePipelinePause));
    }

    pub(super) fn status_module(
        name: &str,
        config_complete: bool,
        credentials: Vec<crate::db::CredentialField>,
    ) -> crate::db::ModuleStatus {
        crate::db::ModuleStatus {
            name: name.to_string(),
            description: String::new(),
            status: "offline".to_string(),
            position: "input".to_string(),
            credentials,
            credential_values: Default::default(),
            config_complete,
            alive: true,
            avg_ms: None,
            ping_ms: None,
            ram_bytes: None,
            autostart: true,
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
            authority: 2,
            price: 0,
            min_rank: 0.0,
            color: String::new(),
            derived_from: None,
            is_remote: false,
        }
    }

    fn boolean_pending(id: &str, title: &str) -> PendingPrompt {
        PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(30),
            prompt: Prompt {
                prompt_id_uuid7: id.to_string(),
                prompt: title.to_string(),
                origin: "engine".to_string(),
                prompt_type: PromptType::Boolean as i32,
                ..Default::default()
            },
            text_input: String::new(),
            form_values: Vec::new(),
            form_focus: 0,
        }
    }

    #[test]
    fn boolean_prompt_sends_y_or_n_in_reason_and_keeps_accepted() {
        for (key, accepted, reason) in [
            ('y', true, "y"),
            ('n', false, "n"),
            ('Y', true, "y"),
            ('N', false, "n"),
        ] {
            let mut s = AppState::new(
                crate::colors::load_colors(&std::path::PathBuf::from("")),
                crate::hotkeys::default_hotkeys(),
            );
            s.active_window = WindowId::Prompts;
            s.pending_prompt.push_back(boolean_pending("p1", "Proceed?"));
            let mut table: supervisor::ProcessTable = Default::default();
            let plugins: Vec<crate::plugins::Plugin> = Vec::new();
            let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
            assert!(handle_prompt_key(
                &mut s,
                KeyEvent::new(KeyCode::Char(key), KeyModifiers::empty()),
                &plugins,
                &mut table,
                &tx,
            ));
            match rx.try_recv() {
                Ok(WsCommand::SendPromptResponse {
                    prompt_id,
                    accepted: got,
                    reason: got_reason,
                    values: got_values,
                }) => {
                    assert_eq!(prompt_id, "p1");
                    assert_eq!(got, accepted, "key {key}");
                    assert_eq!(got_reason, reason, "key {key}");
                    assert!(got_values.is_empty(), "key {key}");
                }
                other => panic!("key {key}: unexpected {:?}", other),
            }
            assert!(s.pending_prompt.is_empty());
        }
    }

    fn form_pending(id: &str, initial_required: &str) -> PendingPrompt {
        use cockatiel_client::proto::PromptField;
        let fields = vec![
            PromptField {
                key: "api".into(),
                label: "API key".into(),
                kind: PromptFieldKind::PromptFieldText as i32,
                required: true,
                initial: initial_required.into(),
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
        PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(30),
            prompt: Prompt {
                prompt_id_uuid7: id.into(),
                fields,
                ..Default::default()
            },
            text_input: String::new(),
            form_values: vec![initial_required.into(), "false".into(), String::new()],
            form_focus: 0,
        }
    }

    #[test]
    fn a_form_prompt_initializes_values_from_initial_and_boolean_defaults() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        let (btx, _brx) = broadcast::channel::<WsEvent>(4);
        handle_ws_event(
            WsEvent::Prompt(form_pending("form-1", "seed").prompt),
            &mut s,
            &tx,
            &btx,
        );
        let p = s.pending_prompt.front().expect("prompt queued");
        assert_eq!(p.form_values, vec!["seed", "false", ""]);
        assert_eq!(p.form_focus, 0);
    }

    #[test]
    fn form_keys_move_focus_edit_fields_and_submit_every_value() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.active_window = WindowId::Prompts;
        s.pending_prompt.push_back(form_pending("form-2", "seed"));
        let mut table: supervisor::ProcessTable = Default::default();
        let plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();

        let mut press = |s: &mut AppState, code: KeyCode| {
            assert!(handle_prompt_key(
                &mut *s,
                KeyEvent::new(code, KeyModifiers::empty()),
                &plugins,
                &mut table,
                &tx,
            ));
        };

        press(&mut s, KeyCode::Backspace);
        press(&mut s, KeyCode::Char('x'));
        assert_eq!(s.pending_prompt[0].form_values[0], "seex");

        press(&mut s, KeyCode::Tab);
        assert_eq!(s.pending_prompt[0].form_focus, 1);
        press(&mut s, KeyCode::Char(' '));
        assert_eq!(s.pending_prompt[0].form_values[1], "true");

        press(&mut s, KeyCode::Tab);
        assert_eq!(s.pending_prompt[0].form_focus, 2);
        press(&mut s, KeyCode::Right);
        assert_eq!(s.pending_prompt[0].form_values[2], "a");

        press(&mut s, KeyCode::Up);
        assert_eq!(s.pending_prompt[0].form_focus, 1);
        press(&mut s, KeyCode::Up);
        assert_eq!(s.pending_prompt[0].form_focus, 0);

        press(&mut s, KeyCode::Enter);
        match rx.try_recv() {
            Ok(WsCommand::SendPromptResponse {
                prompt_id,
                accepted,
                reason,
                values,
            }) => {
                assert_eq!(prompt_id, "form-2");
                assert!(accepted);
                assert_eq!(reason, "");
                assert_eq!(values.get("api").map(String::as_str), Some("seex"));
                assert_eq!(values.get("enabled").map(String::as_str), Some("true"));
                assert_eq!(values.get("mode").map(String::as_str), Some("a"));
            }
            other => panic!("unexpected {:?}", other),
        }
        assert!(s.pending_prompt.is_empty());
    }

    #[test]
    fn a_form_with_an_empty_required_field_does_not_submit() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.active_window = WindowId::Prompts;
        s.pending_prompt.push_back(form_pending("form-3", ""));
        let mut table: supervisor::ProcessTable = Default::default();
        let plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();

        assert!(handle_prompt_key(
            &mut s,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
            &plugins,
            &mut table,
            &tx,
        ));
        assert!(rx.try_recv().is_err(), "empty required field must not submit");
        assert_eq!(s.pending_prompt.len(), 1);
    }

    #[test]
    fn a_new_prompt_is_selected_and_logged_as_action_needed() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        let (btx, _brx) = broadcast::channel::<WsEvent>(4);
        let title = "Action-needed-title-7f3a";
        handle_ws_event(
            WsEvent::Prompt(Prompt {
                prompt_id_uuid7: "new-1".to_string(),
                prompt: title.to_string(),
                origin: "engine".to_string(),
                ..Default::default()
            }),
            &mut s,
            &tx,
            &btx,
        );
        assert_eq!(s.selected_prompt, 0);
        assert_eq!(s.pending_prompt.len(), 1);
        let q = crate::app::SUPERVISOR_LOGS
            .get()
            .expect("supervisor queue initialised");
        let q = q.lock().unwrap();
        assert!(
            q.iter().any(|e| e.message.contains("Action needed:") && e.message.contains(title)),
            "the arrival must be a visible log line: {:?}",
            q.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_new_prompt_does_not_steal_typed_input_but_is_selected_otherwise() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.active_window = WindowId::Prompts;
        s.pending_prompt.push_back(boolean_pending("first", "First"));
        s.pending_prompt[0].text_input = "half-typed".to_string();
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        let (btx, _brx) = broadcast::channel::<WsEvent>(4);
        handle_ws_event(
            WsEvent::Prompt(Prompt {
                prompt_id_uuid7: "second".to_string(),
                prompt: "Second".to_string(),
                origin: "engine".to_string(),
                ..Default::default()
            }),
            &mut s,
            &tx,
            &btx,
        );
        assert_eq!(s.selected_prompt, 0, "typing in the active prompt wins");
        assert_eq!(s.pending_prompt[0].text_input, "half-typed");

        // Once the field is empty, the newest prompt is selected.
        s.pending_prompt[0].text_input.clear();
        handle_ws_event(
            WsEvent::Prompt(Prompt {
                prompt_id_uuid7: "third".to_string(),
                prompt: "Third".to_string(),
                origin: "engine".to_string(),
                ..Default::default()
            }),
            &mut s,
            &tx,
            &btx,
        );
        assert_eq!(s.selected_prompt, s.pending_prompt.len() - 1);
    }

    #[test]
    fn disconnect_clears_engine_prompts_but_keeps_tui_local_ones() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.connected = true;
        s.pending_prompt.push_back(boolean_pending("engine:1", "From engine"));
        s.pending_prompt.push_back(boolean_pending(
            "tui-local:disable-autostart:twitch",
            "Local confirmation",
        ));
        s.selected_prompt = 1;
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        let (btx, _brx) = broadcast::channel::<WsEvent>(4);
        handle_ws_event(WsEvent::Disconnected, &mut s, &tx, &btx);
        assert_eq!(s.pending_prompt.len(), 1);
        assert_eq!(
            s.pending_prompt[0].prompt.prompt_id_uuid7,
            "tui-local:disable-autostart:twitch"
        );
        assert_eq!(s.selected_prompt, 0);
        assert!(!s.connected);
    }

    #[test]
    fn a_credential_session_uses_the_modules_setup_url_and_instructions() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let mut module = status_module(
            "twitch-adapter",
            false,
            vec![crate::db::CredentialField {
                key: "client_id".to_string(),
                label: "Client ID".to_string(),
                sensitive: false,
                optional: false,
                list: false,
            }],
        );
        module.setup_url = "https://dev.twitch.tv/console/apps".to_string();
        start_credential_session(&mut s, module);
        assert_eq!(s.pending_prompt.len(), 1);
        let p = &s.pending_prompt[0].prompt;
        assert_eq!(p.link, "https://dev.twitch.tv/console/apps");
        assert!(p.instructions.contains("Open the setup link"));
        assert!(p.instructions.contains("paste the value here"));
    }

    #[test]
    fn autostart_refuses_incomplete_configs() {
        let complete = status_module("ok", true, Vec::new());
        assert_eq!(autostart_decision(Some(&complete)), AutostartDecision::Launch);

        let no_fields = status_module("broken", false, Vec::new());
        assert_eq!(
            autostart_decision(Some(&no_fields)),
            AutostartDecision::SkipNoCredentialFields
        );

        let fields = status_module(
            "needs-key",
            false,
            vec![crate::db::CredentialField {
                key: "api_key".to_string(),
                label: "API key".to_string(),
                sensitive: true,
                optional: false,
                list: false,
            }],
        );
        assert_eq!(
            autostart_decision(Some(&fields)),
            AutostartDecision::Credentials
        );

        // No engine row yet: keep the historical launch behaviour rather than
        // pretending a module is incomplete.
        assert_eq!(autostart_decision(None), AutostartDecision::Launch);
    }

    #[test]
    fn osc52_payload_is_base64_encoded() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"https://example.com/a"), "aHR0cHM6Ly9leGFtcGxlLmNvbS9h");
    }
}

#[cfg(test)]
mod full_repaint_wiring_tests {
    /// The clear decision is unit-tested on AppState, but the DRAW LOOP living
    /// inside `run_app` is not reachable from a test. Deleting the call site
    /// would silently disable the whole feature while every behavioural test
    /// still passed, so assert the wiring structurally.
    #[test]
    fn the_draw_loop_actually_clears_on_a_shape_change() {
        let src = include_str!("main.rs");
        let start = src.find("async fn run_app(").expect("run_app not found");
        let end = start + src[start..].find("\nasync fn ").expect("end of run_app");
        let body = &src[start..end];

        assert!(
            body.contains("needs_full_repaint("),
            "run_app must ask AppState whether this frame needs a full repaint"
        );
        assert!(
            body.contains("terminal.clear()"),
            "run_app must clear the terminal before a full repaint, otherwise ratatui still diffs"
        );
        // The clear has to happen BEFORE the draw, or it is pointless.
        let clear_at = body.find("terminal.clear()").expect("clear missing");
        let draw_at = body.find("terminal.draw(").expect("draw missing");
        assert!(clear_at < draw_at, "the clear must precede the draw");
    }

    /// The credential-save launch must be driven by the periodic draw tick,
    /// not only by input events: the engine's confirmation can arrive while no
    /// key is pressed, and an input-only check would sit on it forever.
    #[test]
    fn a_confirmed_credential_launch_is_wired_into_the_draw_tick() {
        let src = include_str!("main.rs");
        let start = src.find("async fn run_app(").expect("run_app not found");
        let end = start + src[start..].find("\nasync fn ").expect("end of run_app");
        let run_body = &src[start..end];
        assert!(
            run_body.contains("apply_confirmed_launch("),
            "the draw loop must act on a confirmed credential save"
        );

        let input_start = src
            .find("async fn handle_input_event(")
            .expect("handle_input_event not found");
        let input_end =
            input_start + src[input_start..].find("\nfn handle_prompt_key(").expect("end of input fn");
        let input_body = &src[input_start..input_end];
        assert!(
            !input_body.contains("pending_launch_confirmed"),
            "the launch check must not be input-event-only"
        );
    }

    /// Autostart must wait for the module list (so `config_complete` is known)
    /// rather than firing on the bare `Connected` event.
    #[test]
    fn autostart_gates_on_the_first_complete_module_list() {
        let src = include_str!("main.rs");
        let start = src.find("async fn run_app(").expect("run_app not found");
        let end = start + src[start..].find("\nasync fn ").expect("end of run_app");
        let body = &src[start..end];
        assert!(body.contains("state.stats.module_list_seen"));
        assert!(body.contains("auto_start_once("));
    }

    #[test]
    fn ctrl_l_is_bound_as_the_manual_repaint_escape_hatch() {
        let src = include_str!("main.rs");
        assert!(
            src.contains("force_full_redraw = true"),
            "Ctrl+L must raise the manual full-repaint flag"
        );
        assert!(
            src.contains("KeyModifiers::CONTROL") && src.contains("KeyCode::Char('l')"),
            "the escape hatch must be bound to Ctrl+L"
        );
    }
}

#[cfg(test)]
mod pause_blink_wiring_tests {
    /// `AppState::pause_flash_on` is unit-tested, but its clock lives in the
    /// DRAW LOOP inside `run_app`, which no behavioural test can reach: dropping
    /// the wall-clock derivation would freeze the indicator on one phase (or pin
    /// it hidden) while every other test still passed. Assert the wiring
    /// structurally.
    #[test]
    fn the_blink_phase_is_derived_from_wall_clock() {
        let src = include_str!("main.rs");
        let start = src.find("async fn run_app(").expect("run_app not found");
        let end = start + src[start..].find("\nasync fn ").expect("end of run_app");
        let body = &src[start..end];

        // The phase is published to stats from wall-clock immediately before the
        // draw, so a redraw at any cadence renders the correct phase.
        assert!(
            body.contains("state.stats.pause_flash_tick = elapsed_tick("),
            "the blink phase must be published to stats from wall-clock before the draw"
        );
        // The wake is demand-driven: the deadline must consider the blink.
        assert!(
            body.contains("next_redraw_delay_ms("),
            "the loop must compute a deadline-driven wake"
        );
        // Drawn on every pass of the loop, so a phase flip is painted without a
        // full repaint (see AppState::pause_flash_on).
        assert!(body.contains("terminal.draw("), "the loop must draw each frame");
    }

    #[test]
    fn the_blink_is_not_part_of_the_shape_fingerprint() {
        // If the phase ever moved into ScreenShape, every flip would clear and
        // repaint the whole terminal to change a few glyphs. Pin the decision.
        let app = include_str!("app.rs");
        let shape_at = app.find("pub struct ScreenShape").expect("ScreenShape");
        let shape_end = app[shape_at..].find('}').expect("end of ScreenShape") + shape_at;
        assert!(
            !app[shape_at..shape_end].contains("flash") && !app[shape_at..shape_end].contains("blink"),
            "a blink changes no geometry — it must stay out of the shape fingerprint"
        );
        // ...while the phase still reaches the renderer through stats.
        let db = include_str!("db.rs");
        assert!(db.contains("pub pause_flash_tick: u32"), "the tick must be part of stats");
    }

    #[test]
    fn a_global_binding_is_dispatched_not_swallowed() {
        // handle_global_key now returns dispatchable global actions. The caller
        // has to run them, not just match `Quit` — otherwise the pause key is
        // consumed and silently dropped. (Asserted positively: this file is
        // its own source here, so naming the old form would match the test.)
        let src = include_str!("main.rs");
        let start = src.find("async fn handle_input_event(").expect("handle_input_event");
        let end = start + src[start..].find("\n/// Handle a keypress").expect("end of the key arm");
        let body = &src[start..end];
        let global_at = body
            .find("if let Some(action) = state.handle_global_key(key)")
            .expect("the global binding result must be bound, not pattern-matched away");
        let dispatch_at = body.find("is_dispatchable(&action)").expect("global actions must be dispatched");
        assert!(global_at < dispatch_at, "the dispatch must follow the global lookup");
        assert!(
            body[global_at..].contains("dispatch_action("),
            "a dispatchable global action must reach dispatch_action"
        );
    }
}

#[cfg(test)]
mod terminal_hygiene_tests {
    /// Anything printed to stdout/stderr while the alternate screen + raw mode
    /// are active lands in the middle of the ratatui UI: in raw mode ONLCR is
    /// off, so a bare `\n` never returns the cursor to column 0 and the text
    /// staircases down the screen, scrolling it and pushing the layout up. It
    /// shows up at the cursor, inside a window, or at the bottom depending on
    /// where the cursor happened to be.
    ///
    /// These call sites are allowed because they run BEFORE the UI exists
    /// (engine/user-db launch) or AFTER it is torn down (panic hook, teardown),
    /// or are test-only. Everything else must go through
    /// `app::supervisor_log_global` so it lands in the log window.
    #[test]
    fn no_live_code_prints_directly_to_the_terminal() {
        let src = include_str!("main.rs");
        let allowed = [
            // Panic hook + teardown: run after LeaveAlternateScreen, and a
            // panic message must be visible on the real terminal.
            "TUI panicked",
            "at {}:{}:{}",
            "run with RUST_BACKTRACE",
            "Error: {}",
            // Engine / user-db launch. These run BEFORE enable_raw_mode() and
            // EnterAlternateScreen, so there is no UI to corrupt yet and a
            // failed launch genuinely needs to be visible on the terminal.
            "Launched user database",
            "User DB launch failed",
            "Launched engine",
            "Engine launch failed",
            // Dev-mode banner: printed at the very top of main, before the UI
            // (and its raw mode) starts.
            "[dev] dev mode ON",
            // Teardown of a module process we are killing as we exit.
            "Killing {} (pid {})",
            // Teardown: operator chose to leave the engine + modules running.
            "leaving the engine + modules running",
        ];
        for (i, line) in src.lines().enumerate() {
            let t = line.trim();
            if !t.starts_with("eprintln!") && !t.starts_with("println!") && !t.starts_with("print!") {
                continue;
            }
            assert!(
                allowed.iter().any(|a| line.contains(a)),
                "main.rs:{} prints to the terminal while the UI may be live: {}",
                i + 1,
                t
            );
        }
    }

    #[test]
    fn background_tasks_route_diagnostics_to_the_log_window() {
        // The websocket client reconnects every 3s and the pop-out server logs
        // every handshake, so both used to print constantly, from tokio tasks,
        // with the UI live.
        for (path, body) in [
            ("ws_client.rs", include_str!("ws_client.rs")),
            ("ws_server.rs", include_str!("ws_server.rs")),
            ("supervisor.rs", include_str!("supervisor.rs")),
            ("windows/modules.rs", include_str!("windows/modules.rs")),
        ] {
            assert!(
                !body.contains("eprintln!(\"[ws_client]"),
                "{} still prints websocket-client errors to the terminal",
                path
            );
            assert!(
                !body.contains("eprintln!(\"WS server"),
                "{} still prints websocket-server errors to the terminal",
                path
            );
        }
    }

    #[test]
    fn every_window_name_maps_to_its_detached_view() {
        use crate::app::WindowId;
        for id in [
            WindowId::Logo,
            WindowId::Log,
            WindowId::Modules,
            WindowId::Chart,
            WindowId::Metrics,
            WindowId::Prompts,
            WindowId::Users,
            WindowId::StreamManager,
            WindowId::UserManagement,
            WindowId::Audit,
            WindowId::Timeline,
        ] {
            let view = super::detached_view(id.name());
            assert_eq!(
                view.window_id(),
                id,
                "detached '{}' must open the matching view",
                id.name()
            );
        }
    }

    fn the_popout_gets_its_own_terminal_instead_of_the_parents_tty() {
        let src = include_str!("main.rs");
        let start = src.find("Action::PopOut(window_name) =>").expect("PopOut arm missing");
        let arm = &src[start..start + 1400];
        assert!(
            arm.contains("spawn_in_new_terminal("),
            "the pop-out must be launched into a terminal of its own"
        );
        assert!(
            !arm.contains("std::process::Command::new(&exe)"),
            "the pop-out must not be spawned with inherited stdio onto the parent's tty"
        );
    }
}

#[cfg(test)]
mod engine_lifecycle_tests {
    //! Removing and restarting the ENGINE, and the `--with-engine` /
    //! `--no-engine` launch switch.
    //!
    //! The removal is the load-bearing part. It is a SEQUENCE — ask, wait for
    //! the answer, report it, stop the client, forget the engine — and every
    //! step of it is asserted here at the moment it happens, because the failure
    //! mode is silent in both directions: fire-and-forget is indistinguishable
    //! from an engine that ignored the request, and a client left reconnecting
    //! is an orphan nobody notices until the next boot.
    use super::*;

    /// A modules window with the engine row selected and a live engine: the
    /// state every test here starts from.
    fn engine_state() -> AppState {
        use crate::app::WindowId;
        use crate::windows::ModulesWindow;
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.tree = crate::bsp::single_tree(crate::bsp::ViewType::ModuleManager);
        s.active_window = WindowId::Modules;
        s.connected = true;
        s.stats.engine_status = "connected".to_string();
        s.stats.module_entries = vec![crate::db::ModuleStatus {
            name: "m0".into(),
            description: String::new(),
            status: "connected".into(),
            position: "preprocess".into(),
            credentials: Vec::new(),
            credential_values: Default::default(),
            config_complete: true,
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
        }];
        s.stats.connection = db::ConnectionInfo { ip: "127.0.0.1".into(), port: 9734, pin: 4242 };
        s
    }

    /// The engine's own refusal strings, quoted here so a rename on the engine
    /// side that the TUI's wording no longer matches is a test failure rather
    /// than a silently different message.
    const DISABLED_REFUSAL: &str = "engine_shutdown denied: engine shutdown is disabled (shutdown_on_request is false in config.json)";
    const GATE_REFUSAL: &str = "engine_shutdown denied: not the TUI";

    fn shutdown_result(success: bool, error: &str) -> cockatiel_client::proto::DatabaseQueryResult {
        cockatiel_client::proto::DatabaseQueryResult {
            query_id: ENGINE_SHUTDOWN_QUERY.to_string(),
            success,
            error: error.to_string(),
            result_blob: Vec::new(),
        }
    }

    /// A broadcast sender with no subscribers. The removal never reaches it
    /// (events after the removal are dropped), and a panicking `send` on an
    /// empty channel would be a false failure.
    fn no_broadcast() -> broadcast::Sender<WsEvent> {
        broadcast::channel::<WsEvent>(4).0
    }

    // ── the remove sequence ───────────────────────────────────────────────

    /// The whole sequence, walked in order through the real functions: ask →
    /// wait → report → stop the client → forget the engine.
    #[test]
    fn the_remove_sequence_asks_waits_then_stops_and_forgets() {
        let mut s = engine_state();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();

        // ── 1. ask ──
        begin_engine_removal(&mut s, &tx);
        match rx.try_recv().expect("the request must be sent") {
            WsCommand::SendQuery { query_id, sql } => {
                assert_eq!(query_id, "engine_shutdown", "the engine's own query id");
                // The payload says who asked and nothing else. A `paused`-style
                // field would read as "and toggle something", which is the
                // wrong impression to leave in a log next to a shutdown.
                let parsed: serde_json::Value = serde_json::from_str(&sql).expect("valid json");
                assert!(parsed.get("paused").is_none(), "no pause flag: {}", sql);
                assert!(
                    parsed.get("shutdown_on_request").is_none(),
                    "that flag belongs to the engine's own config, not to a request: {}",
                    sql
                );
                assert_eq!(parsed.as_object().unwrap().len(), 1, "payload: {}", sql);
            }
            other => panic!("expected the shutdown query, got {:?}", other),
        }

        // ── 2. WAIT. Nothing is stopped and nothing is forgotten yet: the
        //    operator is owed an answer, and a refusal is a real answer. ──
        assert!(s.pending_engine_removal.is_some(), "the request must be pending");
        assert!(rx.try_recv().is_err(), "nothing else may be sent while waiting");
        assert!(!s.engine_forgotten(), "the client must still be connected while waiting");
        assert!(!s.stats.engine_removed);
        assert_eq!(s.stats.engine_status, "connected", "the row still shows a live engine");
        assert_eq!(s.stats.connection.port, 9734);

        // The answer arrives through the real event handler (the wire path, not
        // a direct call), as the engine's own "flag is off" refusal.
        handle_ws_event(
            WsEvent::QueryResult {
                query_id: ENGINE_SHUTDOWN_QUERY.to_string(),
                result: shutdown_result(false, DISABLED_REFUSAL),
            },
            &mut s,
            &tx,
            &no_broadcast(),
        );
        assert!(s.pending_engine_removal.is_none(), "the request is answered");

        // ── 3. disconnected, and stopped reconnecting ──
        assert!(s.engine_forgotten(), "the client must be stopped for good");
        assert!(!s.connected);
        assert!(
            matches!(rx.try_recv(), Ok(WsCommand::Disconnect)),
            "the socket must be closed now, not left to the reconnect backoff"
        );

        // ── 4. the TUI's copy of the engine is gone ──
        assert!(s.stats.engine_removed);
        assert!(s.stats.connection.ip.is_empty() && s.stats.connection.port == 0);
        assert!(s.stats.connection.pin == 0);
        assert!(s.stats.module_entries.is_empty());
        assert!(s.stats.pipeline_paused, "no belief about a gate that is gone");
        assert_ne!(s.stats.engine_status, "connected");
        // The supervisor's own module bookkeeping is NOT cleared: those
        // processes are still running under the TUI.
        assert_eq!(s.module_runs.lock().unwrap().len(), 0);
    }

    #[test]
    fn remove_engine_asks_for_confirmation_before_contacting_the_engine() {
        let mut s = engine_state();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let mut supervisor: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            dispatch_action(
                &mut s,
                Action::RemoveEngine,
                &mut supervisor,
                &mut plugins,
                0,
                &tx,
                "127.0.0.1:1".parse().unwrap(),
                "",
            )
            .await
            .unwrap();
        });
        assert!(
            rx.try_recv().is_err(),
            "the shutdown query must wait for confirmation"
        );
        assert!(s.pending_engine_removal.is_none());
        assert!(!s.stats.engine_removed);
        assert_eq!(s.pending_prompt.len(), 1);
        assert_eq!(
            s.pending_prompt[0].prompt.prompt_id_uuid7,
            "tui-local:remove-engine"
        );

        // Answering no cancels without sending anything.
        assert!(handle_prompt_key(
            &mut s,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::empty()),
            &plugins,
            &mut supervisor,
            &tx,
        ));
        assert!(s.pending_prompt.is_empty());
        assert!(rx.try_recv().is_err());
        assert!(s.pending_engine_removal.is_none());

        // Answering yes on a fresh prompt asks the engine.
        let mut s = engine_state();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            dispatch_action(
                &mut s,
                Action::RemoveEngine,
                &mut supervisor,
                &mut plugins,
                0,
                &tx,
                "127.0.0.1:1".parse().unwrap(),
                "",
            )
            .await
            .unwrap();
        });
        assert!(handle_prompt_key(
            &mut s,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty()),
            &plugins,
            &mut supervisor,
            &tx,
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(WsCommand::SendQuery { ref query_id, .. }) if query_id == ENGINE_SHUTDOWN_QUERY
        ));
        assert!(s.pending_engine_removal.is_some());
        assert!(s.pending_prompt.is_empty());
    }

    /// All three answers are NORMAL outcomes and each has to produce its own
    /// line. A refusal that says only "refused" leaves the operator with nothing
    /// to do; an acceptance indistinguishable from a refusal leaves them unsure
    /// whether their engine is gone.
    #[test]
    fn each_shutdown_answer_gets_its_own_operator_facing_line() {
        // 1. Accepted: it is answering and then exiting.
        assert_eq!(
            classify_engine_shutdown(&shutdown_result(true, "")),
            EngineRemovalOutcome::Accepted
        );
        let accepted = engine_removal_note(&EngineRemovalOutcome::Accepted);
        assert!(accepted.contains("accepted"), "{}", accepted);
        assert!(accepted.contains("exiting"), "the engine is on its way out: {}", accepted);

        // 2. Refused by the engine's own flag: STILL RUNNING, and here is both
        //    the reason (the engine's own words) and the key that would change
        //    it.
        assert_eq!(
            classify_engine_shutdown(&shutdown_result(false, DISABLED_REFUSAL)),
            EngineRemovalOutcome::Disabled(DISABLED_REFUSAL.to_string())
        );
        let disabled = engine_removal_note(&EngineRemovalOutcome::Disabled(DISABLED_REFUSAL.to_string()));
        assert!(disabled.contains("STILL RUNNING"), "the operator must learn the process survived: {}", disabled);
        assert!(disabled.contains(DISABLED_REFUSAL), "the engine's own reason is quoted: {}", disabled);
        assert!(disabled.contains("shutdown_on_request"), "and the key that would change it: {}", disabled);
        assert!(disabled.contains("config.json"), "and where that key lives: {}", disabled);

        // 3. Denied by the caller gate, or no answer at all: nothing was told
        //    to exit, so the engine may still be running.
        assert_eq!(
            classify_engine_shutdown(&shutdown_result(false, GATE_REFUSAL)),
            EngineRemovalOutcome::Denied(GATE_REFUSAL.to_string())
        );
        let denied = engine_removal_note(&EngineRemovalOutcome::Denied(GATE_REFUSAL.to_string()));
        assert!(denied.contains("did not accept"), "{}", denied);
        assert!(denied.contains(GATE_REFUSAL), "the engine's reason is quoted: {}", denied);
        assert!(denied.contains("may still be running"), "an unaccepted request is not a stopped engine: {}", denied);

        // Missing detail is reported as missing, never invented into a reason.
        assert_eq!(
            classify_engine_shutdown(&shutdown_result(false, "")),
            EngineRemovalOutcome::Denied("(no detail)".to_string())
        );
        // The classification keys on the config key, so a reworded refusal
        // still lands in the right bucket.
        assert!(matches!(
            classify_engine_shutdown(&shutdown_result(false, "refused: shutdown_on_request is off")),
            EngineRemovalOutcome::Disabled(_)
        ));

        // All three end the same way — the TUI forgets the engine regardless,
        // because a refusal is the engine's policy, not a failed removal — and
        // they are three genuinely different lines.
        for note in [&accepted, &disabled, &denied] {
            assert!(note.contains("forgetting"), "every variant must say the TUI forgot it: {}", note);
        }
        assert_ne!(accepted, disabled);
        assert_ne!(disabled, denied);
        assert_ne!(accepted, denied);
    }

    /// Each outcome really does finish the removal, not just produce a line —
    /// the three paths through the real event handler, since that is the only
    /// place the answer is read.
    #[test]
    fn every_outcome_finishes_the_removal_the_same_way() {
        for result in [
            shutdown_result(true, ""),
            shutdown_result(false, DISABLED_REFUSAL),
            shutdown_result(false, GATE_REFUSAL),
        ] {
            let why = if result.success { "accepted" } else { &result.error }.to_string();
            let mut s = engine_state();
            let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
            begin_engine_removal(&mut s, &tx);
            let _ = rx.try_recv();
            handle_ws_event(
                WsEvent::QueryResult {
                    query_id: ENGINE_SHUTDOWN_QUERY.to_string(),
                    result,
                },
                &mut s,
                &tx,
                &no_broadcast(),
            );
            assert!(s.engine_forgotten(), "the removal must finish: {}", why);
            assert!(s.stats.engine_removed, "the removal must finish: {}", why);
            assert!(matches!(rx.try_recv(), Ok(WsCommand::Disconnect)), "{}", why);
        }
    }

    /// A socket that dies under an unanswered request is the same third answer
    /// arriving a different way, and a request that is never answered at all
    /// must not leave the removal half-done. Without these two the TUI can sit
    /// on "asked, never resolved" for good — with the client still dialling an
    /// engine it was told to forget.
    #[test]
    fn an_unanswered_request_still_finishes_the_removal() {
        // The socket closed first.
        let mut s = engine_state();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        begin_engine_removal(&mut s, &tx);
        assert!(s.pending_engine_removal.is_some());
        let _ = rx.try_recv();
        handle_ws_event(WsEvent::Disconnected, &mut s, &tx, &no_broadcast());
        assert!(s.pending_engine_removal.is_none());
        assert!(s.engine_forgotten(), "the removal still completes");
        assert!(s.stats.engine_removed);
        assert!(matches!(rx.try_recv(), Ok(WsCommand::Disconnect)));

        // The engine went quiet without dropping the socket: the deadline the
        // main loop's ticker acts on.
        let mut s = engine_state();
        let (tx2, _rx2) = mpsc::unbounded_channel::<WsCommand>();
        begin_engine_removal(&mut s, &tx2);
        let deadline = s.pending_engine_removal.expect("pending");
        assert!(
            !removal_deadline_passed(Some(deadline), deadline - Duration::from_millis(1)),
            "a fresh request has time"
        );
        assert!(removal_deadline_passed(Some(deadline), deadline));
        assert!(
            !removal_deadline_passed(None, Instant::now() + Duration::from_secs(600)),
            "no request in flight, no deadline"
        );
        // Nothing is removed by the deadline ALONE — it only decides that the
        // wait is over; the finish is the same call the answer path uses.
        assert!(!s.engine_forgotten());
        if removal_deadline_passed(s.pending_engine_removal, deadline) {
            s.pending_engine_removal = None;
            finish_engine_removal(
                &mut s,
                &tx2,
                EngineRemovalOutcome::Denied(format!("no answer within {}s", ENGINE_SHUTDOWN_TIMEOUT.as_secs())),
            );
        }
        assert!(s.engine_forgotten());
    }

    /// The two ends of the removal switch must be the SAME flag. A structural
    /// check, because the failure is invisible: both `AppState` and `WsClient`
    /// construct their own `Arc<AtomicBool>`, so forgetting the hand-off in
    /// `main()` leaves a client that reconnects forever to an engine the TUI
    /// believes it has forgotten — every behavioural test still passing, because
    /// each one drives one end.
    #[test]
    fn the_app_and_the_client_share_one_removal_switch() {
        let state = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let (tx, _rx) = mpsc::unbounded_channel::<WsEvent>();
        let (_cmd_tx, cmd_rx) = mpsc::unbounded_channel::<WsCommand>();
        let mut client = ws_client::WsClient::new("127.0.0.1".into(), 1, 0, tx, cmd_rx);

        // A fresh client is NOT already stopped: the switch is shared, not
        // pre-set by the constructor.
        assert!(!client.is_stopped());
        // The hand-off main() performs.
        client.stopped = state.engine_detached.clone();

        let mut state = state;
        state.detach_engine();
        assert!(state.engine_forgotten());
        assert!(
            client.is_stopped(),
            "raising the switch on the app must stop the client: they are one flag"
        );
    }

    /// A press while a request is already in flight must not stack a second
    /// one, and a press on an engine already forgotten must say so.
    #[test]
    fn a_second_remove_press_does_not_stack_a_second_request() {
        let mut s = engine_state();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        begin_engine_removal(&mut s, &tx);
        let _ = rx.try_recv();
        begin_engine_removal(&mut s, &tx);
        assert!(rx.try_recv().is_err(), "only one request may be outstanding");
        assert!(s.pending_engine_removal.is_some());

        // Already gone.
        finish_engine_removal(&mut s, &tx, EngineRemovalOutcome::Accepted);
        let _ = rx.try_recv();
        begin_engine_removal(&mut s, &tx);
        assert!(rx.try_recv().is_err(), "a forgotten engine cannot be removed again");
        assert!(s.stats.engine_removed);
    }

    /// Nothing to ask means nothing to wait for: a disconnected engine is
    /// removed without a round trip, and the operator is still told that
    /// nothing was asked of a running process.
    #[test]
    fn a_disconnected_engine_is_removed_without_asking() {
        let mut s = engine_state();
        s.connected = false;
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        begin_engine_removal(&mut s, &tx);
        assert!(s.engine_forgotten());
        assert!(s.stats.engine_removed);
        // No query: there was no engine to ask.
        assert!(matches!(rx.try_recv(), Ok(WsCommand::Disconnect)));
        let note = engine_removal_note(&EngineRemovalOutcome::Denied(
            "not connected to an engine, so there was nothing to ask".to_string(),
        ));
        assert!(note.contains("did not accept"), "{}", note);
    }

    /// After the removal, nothing from the dead connection may put an engine
    /// back. The late `Disconnected` is the real one: the engine answers FIRST
    /// and exits second, so its close always arrives after the removal. A stats
    /// update is the dangerous one — it replaces the whole `GlobalStats` and
    /// would resurrect every cleared number.
    #[test]
    fn a_late_engine_event_cannot_revive_a_removed_engine() {
        let mut s = engine_state();
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        finish_engine_removal(&mut s, &tx, EngineRemovalOutcome::Accepted);

        handle_ws_event(WsEvent::Connected, &mut s, &tx, &no_broadcast());
        assert!(!s.connected, "a forgotten engine cannot reconnect");
        assert!(s.stats.engine_removed);
        assert_ne!(s.stats.engine_status, "connected");

        handle_ws_event(WsEvent::Disconnected, &mut s, &tx, &no_broadcast());
        assert!(s.stats.engine_removed);
        assert_ne!(s.stats.engine_status, "connected");

        // A whole `GlobalStats` from the dead engine: exactly the shape that
        // would resurrect every cleared number if it were not dropped.
        let stale = db::GlobalStats {
            engine_status: "connected".to_string(),
            module_entries: engine_state().stats.module_entries,
            total_messages: 99,
            ..Default::default()
        };
        handle_ws_event(WsEvent::StatsUpdate(stale), &mut s, &tx, &no_broadcast());
        assert!(s.stats.module_entries.is_empty(), "a stale stats update must not come back");
        assert_eq!(s.stats.total_messages, 0);

        // Even the connection details, which arrive on every (re)connect.
        handle_ws_event(
            WsEvent::ConnectionInfo { ip: "10.0.0.1".into(), port: 9734, pin: 42 },
            &mut s,
            &tx,
            &no_broadcast(),
        );
        assert!(s.stats.connection.ip.is_empty() && s.stats.connection.port == 0);

        // And a prompt from the engine it no longer talks to is not queued.
        handle_ws_event(
            WsEvent::Prompt(cockatiel_client::proto::Prompt::default()),
            &mut s,
            &tx,
            &no_broadcast(),
        );
        assert!(s.pending_prompt.is_empty());
    }

    /// "Remove the engine" is a TUI-side forgetting and this is the assertion
    /// that keeps it one. The verb sits one key away from `DeleteModule`, which
    /// really does destroy a module's registration, so the removal path must
    /// contain no file writing, no registry editing and no process killing at
    /// all. (Structural, because there is no honest way to observe "no file was
    /// written" other than reading the code that does the writing.)
    #[test]
    fn removing_the_engine_never_touches_the_engines_files_or_process() {
        let src = include_str!("main.rs");
        let start = src.find("fn finish_engine_removal(").expect("finish_engine_removal");
        let end = start + src[start..].find("\n}\n").expect("end of the fn");
        let body = &src[start..end];
        for forbidden in [
            "write_atomic_0600",
            "remove_file",
            "clear_module_config",
            "remove_from_ordering",
            "engine_config_path",
            "engine_env_path",
            "engine_dir",
            ".kill()",
            "launch_engine",
        ] {
            assert!(
                !body.contains(forbidden),
                "the removal must not touch {:?} — it forgets the engine, it does not destroy it:\n{}",
                forbidden,
                body
            );
        }
        // What it DOES do, in this order: report, stop the client, close the
        // socket, clear the TUI's facts.
        let report = body.find("engine_removal_note").expect("the answer must be reported");
        let stop = body.find("detach_engine()").expect("the client must be stopped");
        let close = body.find("WsCommand::Disconnect").expect("the socket must be closed");
        let forget = body.find("forget_engine()").expect("the TUI's facts must be cleared");
        assert!(report < stop && stop < close && close < forget, "the order is the sequence:\n{}", body);
    }

    /// The two engine-only keys are refused from a MODULE row, and from a
    /// window with no row concept at all — the app's fallback there is "the
    /// first known module", so an unguarded press would act on something the
    /// operator never selected.
    #[test]
    fn the_engine_only_keys_are_refused_off_the_engine_row() {
        use crate::app::WindowId;
        let mut on_module = engine_state();
        select_module_row(&mut on_module);
        assert!(focused_selection_is_module(&on_module));
        for a in [Action::RemoveEngine, Action::RestartEngine] {
            assert!(is_engine_scoped(&a), "{:?} is engine-scoped", a);
            assert!(is_dispatchable(&a), "{:?} must be dispatched", a);
            assert!(!focused_selection_is_engine(&on_module), "a module row is not the engine row");
        }
        // A module action is not engine-scoped: the two lists do not overlap.
        assert!(!is_engine_scoped(&Action::StartModule(String::new())));
        assert!(!is_engine_scoped(&Action::EditConfig(String::new())));

        // The engine row, and a window with no row at all.
        assert!(focused_selection_is_engine(&engine_state()));
        let mut other = engine_state();
        other.tree = crate::bsp::single_tree(crate::bsp::ViewType::Logs);
        other.active_window = WindowId::Log;
        assert!(!focused_selection_is_engine(&other));

        // ...and through the real dispatch, a refused press sends nothing.
        let mut s = engine_state();
        select_module_row(&mut s);
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let mut supervisor: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            for a in [Action::RemoveEngine, Action::RestartEngine] {
                dispatch_action(
                    &mut s,
                    a,
                    &mut supervisor,
                    &mut plugins,
                    0,
                    &tx,
                    "127.0.0.1:1".parse().unwrap(),
                    "",
                )
                .await
                .unwrap();
            }
        });
        assert!(rx.try_recv().is_err(), "a refused press must send nothing");
        assert!(!s.engine_forgotten() && !s.stats.engine_removed);
        assert!(s.pending_engine_removal.is_none());
    }

    /// Move the selection off the engine row and onto the first module. In the
    /// grouped list the first Down lands on the [PRE-PROCESS] header, so keep
    /// pressing until a row that IS a module is selected.
    fn select_module_row(state: &mut AppState) {
        use crate::app::WindowId;
        let mut stats = std::mem::take(&mut state.stats);
        if let Some(w) = state.get_window_mut(WindowId::Modules) {
            for _ in 0..8 {
                w.handle_key(
                    crossterm::event::KeyEvent::new(
                        crossterm::event::KeyCode::Down,
                        crossterm::event::KeyModifiers::empty(),
                    ),
                    &mut stats,
                );
                if w.selection_is_module(&stats) {
                    break;
                }
            }
        }
        state.stats = stats;
    }

    // ── restarting the engine ─────────────────────────────────────────────

    /// Restart: kill the tracked child, launch a new one, and register it under
    /// the SAME key the original launch uses. That key is the load-bearing part
    /// — it is what `drain()` reaps at teardown, so a restart that registered
    /// under any other name is exactly how a restart becomes an orphan.
    ///
    /// The relaunch is injected (a unit test may not start a real engine), so
    /// what is covered is the sequence and the registration. The `Command::spawn`
    /// itself is the part that is not unit-testable, and the same is true of the
    /// reconnect: it is the client's own backoff, the path an engine crash
    /// already takes.
    #[test]
    fn a_restart_kills_the_old_child_and_re_registers_the_new_one() {
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        // A real, harmless child: `ManagedProcess` holds a `std::process::Child`,
        // which cannot be faked, and the KILL is part of what is being tested.
        let old_pid = track_stand_in_engine(&mut table);

        let new = stand_in_child();
        let new_pid = new.id();
        let outcome = restart_engine(&s, &mut table, || Ok(new));

        assert_eq!(outcome, RestartOutcome::Relaunched { old_pid, pid: new_pid });
        // Tracked under the launch key, so teardown reaps it.
        let registered = table.get(ENGINE_PROCESS).expect("the new engine must be registered");
        assert_eq!(registered.lock().unwrap().pid(), new_pid);
        assert_eq!(table.len(), 1, "exactly one supervised engine");
        // ...and the old process is really gone, not merely untracked.
        assert!(
            !supervisor::pid_alive(old_pid as i32),
            "the old engine must be killed, not orphaned"
        );
        // The operator is told what happened to the OLD one as well.
        let note = restart_note(&outcome);
        assert!(note.contains(&old_pid.to_string()), "{}", note);
        assert!(note.contains(&new_pid.to_string()), "{}", note);
        // A restart never detaches the client, so the engine can come back.
        assert!(!s.engine_forgotten());

        registered.lock().unwrap().kill();
    }

    /// The two refusals are different situations and must not be reported as
    /// the same thing: one is "there is no engine", the other is "there is an
    /// engine and it is not ours to kill".
    #[test]
    fn a_restart_is_refused_when_there_is_nothing_to_restart() {
        // Removed from the TUI. Launching one here would create precisely the
        // orphan the removal exists to prevent: the client was told never to
        // reconnect, so a fresh engine would have nobody to talk to.
        let mut s = engine_state();
        s.stats.forget_engine();
        let mut table: supervisor::ProcessTable = Default::default();
        assert_eq!(
            restart_engine(&s, &mut table, || Err("must not launch".to_string())),
            RestartOutcome::Removed
        );
        let removed = restart_note(&RestartOutcome::Removed);
        assert!(removed.contains("removed"), "{}", removed);
        assert!(removed.contains("E"), "the config editor is the way back: {}", removed);

        // Present but not ours — `--no-engine`, or it was already running. The
        // TUI does not launch, so it does not kill.
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        assert_eq!(
            restart_engine(&s, &mut table, || Err("must not launch".to_string())),
            RestartOutcome::NotSupervised
        );
        let not_ours = restart_note(&RestartOutcome::NotSupervised);
        assert!(not_ours.contains("did not launch"), "{}", not_ours);
        assert!(not_ours.contains("--no-engine"), "and how to change that: {}", not_ours);

        // A relaunch that fails says so, and says the config is untouched. The
        // old engine is already dead at that point, which the operator has to be
        // told rather than left to infer from a silence.
        let mut table: supervisor::ProcessTable = Default::default();
        let old_pid = track_stand_in_engine(&mut table);
        let outcome = restart_engine(&s, &mut table, || Err("binary not found".to_string()));
        assert_eq!(outcome, RestartOutcome::Failed { old_pid, error: "binary not found".into() });
        let note = restart_note(&outcome);
        assert!(note.contains("binary not found"), "{}", note);
        assert!(note.contains("untouched"), "{}", note);
        assert!(
            !table.contains_key(ENGINE_PROCESS),
            "a dead engine must not be left looking supervised"
        );
    }

    /// A stand-in engine process, tracked exactly the way the real launch site
    /// tracks the real one (same key, same `ManagedProcess` shape).
    ///
    /// Its own process group, like every supervisor child, so the group TERM in
    /// `ManagedProcess::kill` actually reaches it. Without that the kill would
    /// fall through to the 3s wait-for-child timeout on every run, and the
    /// stand-in's own `sleep` would be left behind.
    fn track_stand_in_engine(table: &mut supervisor::ProcessTable) -> u32 {
        let child = stand_in_child();
        let pid = child.id();
        table.insert(
            ENGINE_PROCESS.to_string(),
            Arc::new(Mutex::new(supervisor::ManagedProcess {
                child,
                terminal_window: None,
                terminal_pidfile: None,
            })),
        );
        pid
    }

    fn stand_in_child() -> std::process::Child {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30"]);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.spawn().expect("spawn a stand-in engine")
    }

    // ── engine start / stop (`S` / `x` on the engine row) ───────────────

    #[test]
    fn starting_an_engine_launches_and_supervises_it() {
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        let outcome = start_engine(&s, &mut table, || Ok(stand_in_child()), || false);
        let EngineStartOutcome::Launched { pid } = outcome else {
            panic!("expected a launch, got {outcome:?}");
        };
        let note = engine_start_note(&outcome);
        assert!(note.contains("launched"), "{}", note);
        assert!(note.contains(&format!("{pid}")), "names the pid: {}", note);
        assert!(
            table.contains_key(ENGINE_PROCESS),
            "a launched engine must be supervised under {}",
            ENGINE_PROCESS
        );
        // A fresh engine boots paused, so "start" must also re-open the
        // pipeline — that is the whole point of pressing start.
        assert!(
            outcome.resume_pipeline(),
            "launching the engine must resume the pipeline"
        );
        assert!(
            engine_start_note(&outcome).contains("resuming"),
            "the launch note must say the pipeline is being resumed"
        );
        // The next start press sees it and declines to double-launch, and —
        // the engine now believed running (not paused) — must NOT pause
        // anything it wasn't already pausing.
        let mut s_running = engine_state();
        s_running.stats.pipeline_paused = false;
        assert_eq!(
            start_engine(&s_running, &mut table, || panic!("must not launch twice"), || false),
            EngineStartOutcome::AlreadySupervised { resumed: false }
        );
        let _ = table.remove(ENGINE_PROCESS);
    }

    #[test]
    fn start_is_refused_after_removal_and_defers_to_a_running_engine() {
        // Removed: the client is stopped forever, so launching a fresh engine
        // would orphan it. Refuse rather than relaunch.
        let mut s = engine_state();
        s.stats.forget_engine();
        let mut table: supervisor::ProcessTable = Default::default();
        assert_eq!(
            start_engine(&s, &mut table, || panic!("must not launch after removal"), || false),
            EngineStartOutcome::Removed
        );
        let note = engine_start_note(&EngineStartOutcome::Removed);
        assert!(note.contains("removed"), "{}", note);

        // Something already listening on the port: connect, don't double-start.
        // The engine state BELIEVES it is paused (boot default is paused), so
        // the outcome must demand a resume — this is the exact bug report:
        // "already listening on port" while the UI still says paused.
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        let outcome =
            start_engine(&s, &mut table, || panic!("must not launch over a live port"), || true);
        assert_eq!(outcome, EngineStartOutcome::AlreadyRunning { resumed: true });
        assert!(
            outcome.resume_pipeline(),
            "an already-listening-but-paused engine must be resumed on start"
        );
        assert!(!table.contains_key(ENGINE_PROCESS), "no process registered");
        let note = engine_start_note(&outcome);
        assert!(note.contains("already listening"), "{}", note);
        assert!(note.contains("resuming"), "the note must say the pipeline resumes: {}", note);

        // The same engine, not paused: start is a no-op that must not resume
        // (nothing to resume) and must not pause either.
        let mut s_running = engine_state();
        s_running.stats.pipeline_paused = false;
        let outcome = start_engine(
            &s_running,
            &mut table,
            || panic!("must not launch over a live port"),
            || true,
        );
        assert_eq!(outcome, EngineStartOutcome::AlreadyRunning { resumed: false });
        assert!(!outcome.resume_pipeline());
        let note = engine_start_note(&outcome);
        assert!(note.contains("pipeline is open"), "{}", note);
    }

    #[test]
    fn start_failure_leaves_nothing_supervised() {
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        let outcome =
            start_engine(&s, &mut table, || Err("port busy".to_string()), || false);
        assert_eq!(outcome, EngineStartOutcome::Failed { error: "port busy".into() });
        assert!(
            !table.contains_key(ENGINE_PROCESS),
            "a failed launch must not be left looking supervised"
        );
        let note = engine_start_note(&outcome);
        assert!(note.contains("port busy"), "{}", note);
        assert!(note.contains("untouched"), "{}", note);
    }

    #[test]
    fn stopping_an_engine_kills_the_supervised_child() {
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        let pid = track_stand_in_engine(&mut table);
        let outcome = stop_engine(&s, &mut table);
        assert_eq!(outcome, EngineStopOutcome::Stopped { pid });
        assert!(!table.contains_key(ENGINE_PROCESS), "killed engine must be deregistered");
        let note = engine_stop_note(&outcome);
        assert!(note.contains("killed"), "{}", note);
    }

    #[test]
    fn stop_is_refused_when_there_is_no_engine_to_own() {
        // Removed: nothing to stop.
        let mut s = engine_state();
        s.stats.forget_engine();
        let mut table: supervisor::ProcessTable = Default::default();
        assert_eq!(stop_engine(&s, &mut table), EngineStopOutcome::Removed);
        let note = engine_stop_note(&EngineStopOutcome::Removed);
        assert!(note.contains("already removed"), "{}", note);

        // Present but not ours (the TUI started `--no-engine`, or connected to
        // an engine it did not launch): do not kill a process we do not own.
        let s = engine_state();
        let mut table: supervisor::ProcessTable = Default::default();
        assert_eq!(stop_engine(&s, &mut table), EngineStopOutcome::NotSupervised);
        let note = engine_stop_note(&EngineStopOutcome::NotSupervised);
        assert!(note.contains("did not launch"), "{}", note);
    }

    // ── --with-engine / --no-engine ───────────────────────────────────────

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// The switch parses as a switch — it takes no value, so it must not eat the
    /// next argument — and the last one given wins, so the pair reads left to
    /// right.
    #[test]
    fn the_engine_launch_switches_parse() {
        // Neither: nothing was said, which is what lets the config decide.
        assert_eq!(parse_cli(&args(&[])).engine_launch, None);
        assert_eq!(parse_cli(&args(&["--with-engine"])).engine_launch, Some(true));
        assert_eq!(parse_cli(&args(&["--no-engine"])).engine_launch, Some(false));
        assert_eq!(parse_cli(&args(&["--no-engine", "--with-engine"])).engine_launch, Some(true));
        assert_eq!(parse_cli(&args(&["--with-engine", "--no-engine"])).engine_launch, Some(false));
        // A value flag right after still finds its value.
        let mixed = parse_cli(&args(&["--no-engine", "--port", "1234", "--with-engine"]));
        assert_eq!(mixed.engine_launch, Some(true));
        assert_eq!(mixed.override_port, Some(1234));
    }

    /// `--dev`/`-d` is a switch (takes no value) and does not swallow the next
    /// flag's value.
    #[test]
    fn the_dev_flag_parses_and_takes_no_value() {
        assert!(!parse_cli(&args(&[])).dev);
        assert!(parse_cli(&args(&["--dev"])).dev);
        assert!(parse_cli(&args(&["-d"])).dev);
        let cli = parse_cli(&args(&["--dev", "--port", "1234"]));
        assert!(cli.dev);
        assert_eq!(cli.override_port, Some(1234));
        // `--noclear` is a switch too.
        assert!(parse_cli(&args(&["--dev", "--noclear"])).noclear);
        assert!(!parse_cli(&args(&["--dev"])).noclear);
    }

    /// The pre-existing flags must parse exactly as they did. A refactor of the
    /// hand-rolled loop is precisely where a working flag goes missing without
    /// anyone noticing, and `-p` is `--port` — NOT a free short flag for
    /// anything new.
    #[test]
    fn the_pre_existing_flags_still_parse() {
        let full = parse_cli(&args(&[
            "--detached",
            "log",
            "--ws-addr",
            "127.0.0.1:9",
            "--ws-token",
            "tok",
            "--ip",
            "1.2.3.4",
            "-i",
            "5.6.7.8",
            "--port",
            "9999",
            "-p",
            "1111",
            "--pin",
            "2222",
        ]));
        assert_eq!(
            full,
            CliArgs {
                detached_window: Some("log".into()),
                ws_parent_addr: Some("127.0.0.1:9".into()),
                ws_parent_token: Some("tok".into()),
                // `-i` is the last one given, so it wins over `--ip`.
                override_ip: Some("5.6.7.8".into()),
                // ...and `-p` is `--port`, the same as it always was.
                override_port: Some(1111),
                override_pin: Some(2222),
                engine_launch: None,
                install_root: None,
                modules_dir: None,
                dev: false,
                noclear: false,
            }
        );
        // The install-root / modules-dir value flags parse like every other
        // value flag.
        let located = parse_cli(&args(&["--install-root", "/opt/cockatiel", "--modules-dir", "/srv/modules"]));
        assert_eq!(located.install_root, Some(PathBuf::from("/opt/cockatiel")));
        assert_eq!(located.modules_dir, Some(PathBuf::from("/srv/modules")));
        assert_eq!(parse_cli(&args(&["-p", "1234"])).override_port, Some(1234));
        assert_eq!(parse_cli(&args(&["--pin", "4321"])).override_pin, Some(4321));
        // A value flag with nothing after it is stepped over, not a panic — and
        // an argument that LOOKS like a flag is still consumed as the value,
        // which is the leniency (and the sharp edge) the loop always had.
        let dangling = parse_cli(&args(&["--port", "--pin", "77"]));
        assert_eq!(dangling.override_port, None, "'--pin' is eaten as the port");
        assert_eq!(dangling.override_pin, None, "...so the pin is lost with it");
        let trailing = parse_cli(&args(&["--port"]));
        assert_eq!(trailing.override_port, None, "a trailing flag is simply ignored");
        // Unknown arguments are ignored rather than fatal.
        assert_eq!(parse_cli(&args(&["--wat", "1", "--no-engine"])).engine_launch, Some(false));
    }

    /// The precedence: the flag beats the config, the config beats the built-in
    /// default, and the built-in default is LAUNCH — starting without the engine
    /// is the special case, never the accident.
    #[test]
    fn the_flag_beats_the_config_and_the_default_is_to_launch() {
        // The whole matrix, spelled out.
        for (flag, config, expected) in [
            (Some(true), Some(true), true),
            (Some(true), Some(false), true),
            (Some(true), None, true),
            (Some(false), Some(true), false),
            (Some(false), Some(false), false),
            (Some(false), None, false),
            (None, Some(true), true),
            (None, Some(false), false),
            // No flag, no key: launch. This is the row that must never change.
            (None, None, true),
        ] {
            assert_eq!(
                should_launch_engine(flag, config),
                expected,
                "flag={:?} config={:?} must be {}",
                flag,
                config,
                expected
            );
        }
    }

    /// The probe and the flag compose: neither alone is enough. Launching over an
    /// engine that is already listening means two engines and one port, and
    /// launching when `--no-engine` was typed means starting the exact process
    /// the operator said not to start.
    #[test]
    fn the_probe_and_the_flag_have_to_agree_before_anything_is_launched() {
        // (already_up, should_launch) -> launch?
        for (up, want, expected) in [
            (false, true, true),  // the ordinary case: nothing there, we want one
            (true, true, false),  // somebody's engine is already listening
            (false, false, false), // --no-engine
            (true, false, false),  // --no-engine, and there is one to use anyway
        ] {
            assert_eq!(
                engine_start_decision(up, want),
                expected,
                "already_up={} should_launch={}",
                up,
                want
            );
        }
    }

    /// `--no-engine` is about the ENGINE and nothing else. The user database and
    /// the module registration must stay outside the gate, or pointing the TUI
    /// at somebody else's engine silently costs it its database and its modules
    /// — and the engine needs both. Structural, because the launches are
    /// processes: the assertion is about what the guard is wrapped around.
    #[test]
    fn no_engine_gates_the_engine_launch_and_nothing_else() {
        let src = include_str!("main.rs");
        let start = src.find("if engine_start_decision(").expect("the launch gate");
        let end = start + src[start..].find("\n        }\n").expect("end of the guarded block");
        let block = &src[start..end];

        // What is inside: the engine, and the wait for its config afterwards.
        assert!(block.contains("supervisor::launch_engine()"), "the gate is on the engine launch:\n{}", block);
        // What is NOT: the other two services, and the plugin discovery the
        // engine needs to approve them.
        for outside in [
            "launch_user_db",
            "register_module",
            "add_to_ordering",
            "discover_plugins",
        ] {
            assert!(
                !block.contains(outside),
                "{:?} must not be behind the engine-launch gate:\n{}",
                outside,
                block
            );
        }
        // The user database is provisioned by the RUN LOOP (build-on-demand +
        // launch), never behind the engine gate: the launch moved out of main()'s
        // setup into `handle_user_db_provision`, so the gate cannot reach it.
        assert!(
            src.contains("fn provision_user_db("),
            "the user database is provisioned by the run loop"
        );
        assert!(
            src.contains("fn handle_user_db_provision("),
            "the run loop launches the user database"
        );
        // The gate is the decision function, not a bare boolean: a later edit
        // cannot quietly drop the "already running" half of the condition.
        assert!(src.contains("engine_start_decision(engine_up, should_launch)"));
    }
}

#[cfg(test)]
mod startup_failed_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn within_the_window_stays_starting() {
        let fresh = Instant::now();
        assert_eq!(
            startup_failed_status(Some(fresh), "some error"),
            None,
            "a just-started module is still legitimately starting"
        );
    }

    #[test]
    fn past_the_window_with_an_error_reports_the_reason() {
        let long_ago = Instant::now() - (STARTUP_FAILED_AFTER + Duration::from_secs(1));
        let status = startup_failed_status(Some(long_ago), "download failed: network down")
            .expect("must fail");
        assert!(status.starts_with("startup failed: "), "{status}");
        assert!(status.contains("network down"), "{status}");
    }

    #[test]
    fn past_the_window_without_an_error_uses_the_default() {
        let long_ago = Instant::now() - (STARTUP_FAILED_AFTER + Duration::from_secs(1));
        let status = startup_failed_status(Some(long_ago), "").expect("must fail");
        assert!(status.contains("did not connect"), "{status}");
    }

    #[test]
    fn never_started_is_not_a_failure() {
        assert_eq!(startup_failed_status(None, ""), None);
    }
}

#[cfg(test)]
mod stale_connected_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A stale "connected" run the engine has stopped reporting fires.
    #[test]
    fn stale_connected_fires() {
        let now = Instant::now();
        let last_seen = now - (STALE_CONNECTED_AFTER + Duration::from_secs(1));
        assert!(should_restart_stale(
            "connected",
            false,
            Some(last_seen),
            now,
            STALE_CONNECTED_AFTER,
        ));
    }

    /// Exactly at the threshold counts as stale (`>=`).
    #[test]
    fn exactly_at_threshold_fires() {
        let now = Instant::now();
        let last_seen = now - STALE_CONNECTED_AFTER;
        assert!(should_restart_stale(
            "connected",
            false,
            Some(last_seen),
            now,
            STALE_CONNECTED_AFTER,
        ));
    }

    /// Still within the window does not fire (the module may just be reconnecting).
    #[test]
    fn within_threshold_does_not_fire() {
        let now = Instant::now();
        let last_seen = now - (STALE_CONNECTED_AFTER - Duration::from_secs(1));
        assert!(!should_restart_stale(
            "connected",
            false,
            Some(last_seen),
            now,
            STALE_CONNECTED_AFTER,
        ));
    }

    /// A module the engine still reports connected is healthy, however long.
    #[test]
    fn engine_connected_does_not_fire() {
        let now = Instant::now();
        let last_seen = now - (STALE_CONNECTED_AFTER * 10);
        assert!(!should_restart_stale(
            "connected",
            true,
            Some(last_seen),
            now,
            STALE_CONNECTED_AFTER,
        ));
    }

    /// Missing last-seen (entry vanished before we ever recorded a connect)
    /// never fires on the first poll.
    #[test]
    fn missing_last_seen_does_not_fire() {
        let now = Instant::now();
        assert!(!should_restart_stale(
            "connected",
            false,
            None,
            now,
            STALE_CONNECTED_AFTER,
        ));
    }

    /// Every non-"connected" run status is out of scope: starting is handled by
    /// STARTUP_FAILED_AFTER, and the rest are already in the crash ladder.
    #[test]
    fn other_run_statuses_never_fire() {
        let now = Instant::now();
        let last_seen = now - (STALE_CONNECTED_AFTER + Duration::from_secs(1));
        for status in ["starting", "stopped", "crashed", "restarting", "building"] {
            assert!(
                !should_restart_stale(status, false, Some(last_seen), now, STALE_CONNECTED_AFTER),
                "{status} must never fire the stale check"
            );
        }
    }
}

#[cfg(test)]
mod module_stop_tests {
    //! Stopping a module must work no matter what the module is doing — in
    //! particular while it is parked on a Prompt awaiting the operator. These
    //! tests pin the two halves of that guarantee: `StopModule` delegates the
    //! stop to the engine and clears the module's stale prompt, and no automatic
    //! recovery path may relaunch a module the operator explicitly stopped.
    use super::*;
    use crate::app::{PendingPrompt, Window, WindowId};
    use std::time::{Duration, Instant};

    /// App state with the `youtube-adapter` module row selected and a pending
    /// `"No active streams found"` prompt from it — the exact reported shape.
    fn module_state(status: &str) -> AppState {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.connected = true;
        s.stats.engine_status = "connected".to_string();
        s.stats.module_entries = vec![crate::db::ModuleStatus {
            name: "youtube-adapter".into(),
            description: String::new(),
            status: "connected".into(),
            position: "input".into(),
            credentials: Vec::new(),
            credential_values: Default::default(),
            config_complete: true,
            alive: true,
            avg_ms: None,
            ping_ms: None,
            ram_bytes: None,
            autostart: true,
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
        }];

        // The modules window opens on the engine row; move the cursor down onto
        // the module row so `StopModule` is NOT redirected to the engine.
        let mut win = crate::windows::ModulesWindow::new();
        {
            let mut stats = std::mem::take(&mut s.stats);
            for _ in 0..8 {
                win.handle_key(
                    crossterm::event::KeyEvent::new(
                        crossterm::event::KeyCode::Down,
                        crossterm::event::KeyModifiers::empty(),
                    ),
                    &mut stats,
                );
                if win.selection_is_module(&stats) {
                    break;
                }
            }
            s.stats = stats;
        }
        s.tree = crate::bsp::tree_with_window(crate::bsp::ViewType::ModuleManager, Box::new(win));
        s.active_window = WindowId::Modules;

        s.module_runs
            .lock()
            .unwrap()
            .insert("youtube-adapter".into(), status.into());
        s.pending_prompt.push_back(PendingPrompt {
            deadline: Instant::now() + Duration::from_secs(300),
            prompt: cockatiel_client::proto::Prompt {
                prompt_id_uuid7: "prompt-1".into(),
                prompt: "No active streams found".into(),
                origin: "youtube-adapter".into(),
                input_label: "Video ID or URL".into(),
                prompt_type: cockatiel_client::proto::PromptType::String as i32,
                ..Default::default()
            },
            text_input: String::new(),
            form_values: Vec::new(),
            form_focus: 0,
        });
        s
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stop_delegates_to_the_engine_and_clears_its_prompt() {
        let mut s = module_state("connected");
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();

        dispatch_action(
            &mut s,
            Action::StopModule("youtube-adapter".into()),
            &mut table,
            &mut plugins,
            0,
            &tx,
            "127.0.0.1:1".parse().unwrap(),
            "",
        )
        .await
        .unwrap();

        assert_eq!(
            s.module_runs
                .lock()
                .unwrap()
                .get("youtube-adapter")
                .map(|s| s.as_str()),
            Some("stopped")
        );
        assert!(
            s.pending_prompt.is_empty(),
            "a stopped module's queued prompt must be dropped, not left to time out"
        );
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => {
                assert_eq!(query_id, "module_stop");
                assert_eq!(sql, serde_json::json!({ "name": "youtube-adapter" }).to_string());
            }
            other => panic!("expected a module_stop query, got {other:?}"),
        }
    }

    /// The unguarded startup-rebuild path was the hole: a process monitor that
    /// observed a deliberate stop while the run status still read "starting"
    /// would hand the module to the rebuild ladder and relaunch it. An explicit
    /// stop must win.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_explicitly_stopped_module_is_not_rebuilt() {
        let mut s = module_state("stopped");
        let mut table: supervisor::ProcessTable = Default::default();
        let plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (dummy_tx, _dummy_rx) = mpsc::unbounded_channel::<WsCommand>();
        handle_startup_crash(&mut s, "youtube-adapter", &mut table, &plugins, &dummy_tx).await;
        assert!(
            s.rebuild_attempts.lock().unwrap().is_empty(),
            "a stopped module must never be queued for a rebuild"
        );
        assert!(table.is_empty(), "nothing may be relaunched");
    }

    /// Contrast: for a genuinely-starting module (not stopped) the rebuild path
    /// still runs, so the guard is specific rather than disabling recovery.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_starting_module_is_still_rebuilt() {
        let mut s = module_state("starting");
        let mut table: supervisor::ProcessTable = Default::default();
        let plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (dummy_tx, _dummy_rx) = mpsc::unbounded_channel::<WsCommand>();
        handle_startup_crash(&mut s, "youtube-adapter", &mut table, &plugins, &dummy_tx).await;
        assert_eq!(
            s.rebuild_attempts
                .lock()
                .unwrap()
                .get("youtube-adapter")
                .copied(),
            Some(1),
            "a starting crash must still advance the rebuild ladder"
        );
    }

    /// A confirmed credential save delegates the relaunch to the engine rather
    /// than killing a local child: it clears the pending state and sends a
    /// `module_start` query (the engine stops any existing child itself).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_confirmed_save_requests_an_engine_relaunch() {
        let mut s = module_state("connected");
        s.pending_launch = Some("youtube-adapter".into());
        s.pending_launch_confirmed = true;
        let manifest: crate::plugins::ModuleManifest =
            serde_json::from_str(r#"{"name":"youtube-adapter"}"#).unwrap();
        let plugins = vec![crate::plugins::Plugin {
            manifest,
            directory: std::path::PathBuf::new(),
        }];
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();

        apply_confirmed_launch(&mut s, &plugins, &tx);

        assert!(!s.pending_launch_confirmed);
        assert!(s.pending_launch.is_none());
        assert_eq!(
            s.module_runs
                .lock()
                .unwrap()
                .get("youtube-adapter")
                .map(|s| s.as_str()),
            Some("starting"),
            "the relaunch is delegated to the engine, so the TUI marks it starting"
        );
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => {
                assert_eq!(query_id, "module_start");
                let payload: serde_json::Value = serde_json::from_str(&sql).unwrap();
                assert_eq!(payload["name"], "youtube-adapter");
            }
            other => panic!("expected a module_start query, got {other:?}"),
        }
    }

    fn remote_node_state() -> AppState {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.connected = true;
        s.tree = crate::bsp::tree_with_window(
            crate::bsp::ViewType::ModuleManager,
            Box::new(crate::windows::ModulesWindow::new()),
        );
        s.active_window = WindowId::Modules;
        s
    }

    fn recv_query(rx: &mut mpsc::UnboundedReceiver<WsCommand>) -> (String, String) {
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => (query_id, sql),
            other => panic!("expected a query, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn open_add_menu_dispatch_opens_the_chooser_and_focuses_modules() {
        let mut s = remote_node_state();
        // Even with another window marked active, the global action focuses the
        // modules window and opens the chooser there.
        s.active_window = WindowId::Log;
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, _rx) = mpsc::unbounded_channel::<WsCommand>();
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        dispatch_action(
            &mut s,
            Action::OpenAddMenu,
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        assert_eq!(s.active_window, WindowId::Modules);
        let w = s.window_by_id(WindowId::Modules).unwrap();
        assert!(w.in_dialog(), "the add chooser must be open");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_node_actions_send_contract_queries_and_refresh_node_list() {
        let mut s = remote_node_state();
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();

        dispatch_action(
            &mut s,
            Action::OpenRemoteNodes,
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        assert!(s
            .window_by_id(WindowId::Modules)
            .unwrap()
            .wants_remote_nodes_poll());
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
        let poll_ids: Vec<String> = poll_set_for(&s).into_iter().map(|(k, _)| k).collect();
        assert!(
            poll_ids.iter().any(|k| k == "node_list"),
            "the open panel must poll node_list: {:?}",
            poll_ids
        );

        dispatch_action(
            &mut s,
            Action::NodeConnect {
                host: "10.0.0.2".to_string(),
                port: 9000,
                name: "Studio".to_string(),
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_connect");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["host"], "10.0.0.2");
        assert_eq!(parsed["port"], 9000);
        assert_eq!(parsed["name"], "Studio");
        assert!(parsed.get("modules").is_none(), "connect must not send module names: {parsed}");
        assert_eq!(parsed["start"], true);
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));

        dispatch_action(
            &mut s,
            Action::NodeAddModules {
                node_id: "node-1".to_string(),
                system_name: "Studio".to_string(),
                modules: vec!["tts-rs".to_string(), "clip-rs".to_string()],
                start: true,
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_add_modules");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({
                "node_id": "node-1",
                "system_name": "Studio",
                "modules": ["tts-rs", "clip-rs"],
                "start": true
            })
        );
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
        assert_eq!(recv_query(&mut rx), ("module_list".to_string(), "SELECT 1".to_string()));

        dispatch_action(
            &mut s,
            Action::NodeApprove("pending-1".to_string()),
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_approve");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({"node_id": "pending-1"})
        );
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));

        dispatch_action(
            &mut s,
            Action::NodeDeny("pending-2".to_string()),
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_deny");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({"node_id": "pending-2"})
        );
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));

        dispatch_action(
            &mut s,
            Action::NodeSetListen {
                node_id: "node-1".to_string(),
                bind_addr: "0.0.0.0".to_string(),
                port: 9443,
                enabled: true,
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_set_listen");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({
                "node_id": "node-1",
                "bind_addr": "0.0.0.0",
                "port": 9443,
                "enabled": true
            })
        );
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));

        dispatch_action(
            &mut s,
            Action::NodeRefresh,
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
    }

    fn key_for(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_add_modules_with_a_local_base_queues_share_prompt_and_yes_sends_share_settings() {
        let mut s = remote_node_state();
        s.stats.module_entries = vec![super::tests::status_module("fish", true, Vec::new())];
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();

        dispatch_action(
            &mut s,
            Action::NodeAddModules {
                node_id: "node-1".to_string(),
                system_name: "sr4".to_string(),
                modules: vec!["fish".to_string()],
                start: true,
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();

        assert!(
            rx.try_recv().is_err(),
            "node_add_modules must wait for the local share prompt"
        );
        assert_eq!(s.pending_prompt.len(), 1);
        let prompt = &s.pending_prompt[0].prompt;
        assert_eq!(prompt.prompt, "Share settings?");
        assert!(
            prompt.details.contains("sr4-fish")
                && prompt.details.contains("fish module")
                && prompt.details.contains("same settings"),
            "prompt details must name the alias and base module: {}",
            prompt.details
        );
        assert!(prompt.yes_dialog.contains("use same settings"));
        assert!(prompt.no_dialog.contains("keep separate"));
        assert!(prompt.prompt_id_uuid7.starts_with("tui-local:"));
        assert_eq!(s.active_window, WindowId::Prompts);

        // The Prompts subwindow renders this local prompt like any other.
        {
            let mut win = crate::windows::PromptsWindow::new();
            let area = ratatui::layout::Rect::new(0, 0, 140, 30);
            let mut buf = ratatui::buffer::Buffer::empty(area);
            let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
            win.render(
                area,
                &mut buf,
                true,
                &s.stats,
                &colors,
                &crate::hotkeys::default_hotkeys(),
                s.pending_prompt.make_contiguous(),
            );
            let mut screen = String::new();
            for y in 0..area.height {
                for x in 0..area.width {
                    screen.push_str(buf[(x, y)].symbol());
                }
                screen.push('\n');
            }
            assert!(screen.contains("Share settings?"), "{screen}");
            assert!(screen.contains("sr4-fish"), "{screen}");
            assert!(screen.contains("fish module"), "{screen}");
        }

        assert!(handle_prompt_key(
            &mut s,
            key_for('y'),
            &plugins,
            &mut table,
            &tx,
        ));
        assert!(s.pending_prompt.is_empty());
        assert!(s.pending_node_adds.is_empty());
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_add_modules");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({
                "node_id": "node-1",
                "system_name": "sr4",
                "modules": ["fish"],
                "start": true,
                "share_settings": {"fish": "fish"}
            })
        );
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
        assert_eq!(recv_query(&mut rx), ("module_list".to_string(), "SELECT 1".to_string()));
        assert!(
            rx.try_recv().is_err(),
            "a TUI-local prompt must never send a PromptResponse to the engine"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_add_modules_share_prompt_no_omits_share_settings() {
        let mut s = remote_node_state();
        s.stats.module_entries = vec![super::tests::status_module("fish", true, Vec::new())];
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();

        dispatch_action(
            &mut s,
            Action::NodeAddModules {
                node_id: "node-1".to_string(),
                system_name: "sr4".to_string(),
                modules: vec!["fish".to_string()],
                start: true,
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        assert!(handle_prompt_key(
            &mut s,
            key_for('n'),
            &plugins,
            &mut table,
            &tx,
        ));
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_add_modules");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["modules"], serde_json::json!(["fish"]));
        assert!(
            parsed.get("share_settings").is_none(),
            "no must omit share_settings entirely: {parsed}"
        );
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
        assert_eq!(recv_query(&mut rx), ("module_list".to_string(), "SELECT 1".to_string()));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_add_modules_queues_one_prompt_per_matching_source_and_waits_for_all() {
        let mut s = remote_node_state();
        s.stats.module_entries = vec![
            super::tests::status_module("fish", true, Vec::new()),
            super::tests::status_module("tts-rs", true, Vec::new()),
            super::tests::status_module("clip-rs", true, Vec::new()),
        ];
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();

        dispatch_action(
            &mut s,
            Action::NodeAddModules {
                node_id: "node-1".to_string(),
                system_name: "sr4".to_string(),
                modules: vec![
                    "fish".to_string(),
                    "tts-rs".to_string(),
                    "unmatched".to_string(),
                ],
                start: true,
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();

        assert_eq!(s.pending_prompt.len(), 2, "one prompt per matching source only");
        let ids: Vec<String> = s
            .pending_prompt
            .iter()
            .map(|p| p.prompt.prompt_id_uuid7.clone())
            .collect();
        assert_ne!(ids[0], ids[1], "each queued prompt id must be unique");
        assert!(s.pending_prompt[0].prompt.details.contains("sr4-fish"));
        assert!(s.pending_prompt[1].prompt.details.contains("sr4-tts-rs"));

        // Answering the first prompt must not send yet.
        assert!(handle_prompt_key(
            &mut s,
            key_for('y'),
            &plugins,
            &mut table,
            &tx,
        ));
        assert_eq!(s.pending_prompt.len(), 1);
        assert!(rx.try_recv().is_err(), "still waiting on the second prompt");

        // The second answer (no) finishes the request.
        assert!(handle_prompt_key(
            &mut s,
            key_for('n'),
            &plugins,
            &mut table,
            &tx,
        ));
        assert!(s.pending_prompt.is_empty());
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_add_modules");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            parsed["share_settings"],
            serde_json::json!({"fish": "fish"}),
            "only the accepted source is shared: {parsed}"
        );
        assert_eq!(parsed["modules"], serde_json::json!(["fish", "tts-rs", "unmatched"]));
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
        assert_eq!(recv_query(&mut rx), ("module_list".to_string(), "SELECT 1".to_string()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_add_modules_with_no_matching_local_module_sends_immediately() {
        let mut s = remote_node_state();
        s.stats.module_entries = vec![super::tests::status_module("unrelated", true, Vec::new())];
        let mut table: supervisor::ProcessTable = Default::default();
        let mut plugins: Vec<crate::plugins::Plugin> = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();

        dispatch_action(
            &mut s,
            Action::NodeAddModules {
                node_id: "node-1".to_string(),
                system_name: "sr4".to_string(),
                modules: vec!["fish".to_string()],
                start: true,
            },
            &mut table,
            &mut plugins,
            0,
            &tx,
            addr,
            "",
        )
        .await
        .unwrap();
        assert!(s.pending_prompt.is_empty());
        assert!(s.pending_node_adds.is_empty());
        let (query_id, payload) = recv_query(&mut rx);
        assert_eq!(query_id, "node_add_modules");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert!(parsed.get("share_settings").is_none());
        assert_eq!(recv_query(&mut rx), ("node_list".to_string(), "SELECT 1".to_string()));
        assert_eq!(recv_query(&mut rx), ("module_list".to_string(), "SELECT 1".to_string()));
    }

    #[test]
    fn node_control_feedback_describes_connect_and_listen_results() {
        let result = |query_id: &str, success: bool, error: &str, body: serde_json::Value| {
            cockatiel_client::proto::DatabaseQueryResult {
                query_id: query_id.to_string(),
                success,
                error: error.to_string(),
                result_blob: body.to_string().into_bytes(),
            }
        };
        let (msg, err) = node_control_feedback(
            "node_connect",
            &result(
                "node_connect",
                true,
                "",
                serde_json::json!({
                    "node_id": "n1",
                    "accepted": true,
                    "online": true,
                    "address": "10.0.0.2:9000",
                    "placements": ["tts-rs"],
                    "started": ["tts-rs"],
                    "warning": "one instance is still starting"
                }),
            ),
        );
        assert!(!err, "{msg}");
        assert!(msg.contains("Connected to 10.0.0.2:9000"), "{msg}");
        assert!(msg.contains("online"), "{msg}");
        assert!(msg.contains("placed: tts-rs"), "{msg}");
        assert!(msg.contains("started: tts-rs"), "{msg}");
        assert!(msg.contains("warning"), "{msg}");
        for forbidden in ["certificate", "fingerprint", "token", "join"] {
            assert!(!msg.to_lowercase().contains(forbidden), "{msg}");
        }

        let (msg, err) = node_control_feedback(
            "node_connect",
            &result(
                "node_connect",
                true,
                "",
                serde_json::json!({"accepted": false, "warning": "unreachable"}),
            ),
        );
        assert!(err);
        assert!(msg.contains("not accepted"), "{msg}");

        let (msg, err) = node_control_feedback(
            "node_set_listen",
            &result(
                "node_set_listen",
                true,
                "",
                serde_json::json!({"bind_addr": "0.0.0.0", "port": 9443, "enabled": true}),
            ),
        );
        assert!(!err);
        assert!(msg.contains("0.0.0.0:9443") && msg.contains("enabled"), "{msg}");

        let (msg, err) = node_control_feedback(
            "node_add_modules",
            &result(
                "node_add_modules",
                true,
                "",
                serde_json::json!({"modules": ["Studio-tts-rs", "Studio-clip-rs"]}),
            ),
        );
        assert!(!err, "{msg}");
        assert!(msg.contains("Studio-tts-rs"), "{msg}");
        assert!(msg.contains("Studio-clip-rs"), "{msg}");

        let (msg, err) = node_control_feedback(
            "node_approve",
            &result("node_approve", false, "boom", serde_json::json!({})),
        );
        assert!(err);
        assert!(msg.contains("node_approve failed: boom"), "{msg}");
    }

    #[test]
    fn a_header_click_on_a_divider_does_not_open_on_press() {
        // The lower child's row 0 is both its header and the split's divider.
        assert!(!header_opens_on_press(true, true), "a divider press starts a drag, not a menu");
        assert!(header_opens_on_press(true, false), "a plain header press opens the menu");
        assert!(!header_opens_on_press(false, false), "a body press is not a header");
    }

    #[test]
    fn a_divider_header_click_opens_only_when_the_release_did_not_move() {
        let at = (10u16, 5u16);
        // Press without a divider records no drag_start.
        assert!(!header_click_finished(None, at, true));
        // Same cell, header: a plain click on a divider row.
        assert!(header_click_finished(Some(at), at, true));
        // Moved release: an actual drag.
        assert!(!header_click_finished(Some(at), (11, 5), true));
        assert!(!header_click_finished(Some(at), (10, 6), true));
        // Same cell but no longer a header: nothing to open.
        assert!(!header_click_finished(Some(at), at, false));
    }
}

#[cfg(test)]
mod hotkey_and_reorder_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn mk_module(name: &str, position: &str) -> crate::db::ModuleStatus {
        crate::db::ModuleStatus {
            name: name.to_string(),
            description: String::new(),
            status: "connected".to_string(),
            position: position.to_string(),
            credentials: Vec::new(),
            credential_values: Default::default(),
            config_complete: true,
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

    #[test]
    fn force_rebuild_start_has_no_default_binding() {
        let hk = crate::hotkeys::default_hotkeys();
        let key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        assert!(!is_force_rebuild_start_key(&hk, "modules", key));
        assert!(!is_force_rebuild_start_key(
            &hk,
            "modules",
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT)
        ));
    }

    #[test]
    fn force_start_sends_force_true_to_the_engine() {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        let manifest: crate::plugins::ModuleManifest =
            serde_json::from_str(r#"{"name":"m0"}"#).unwrap();
        let plugins = vec![crate::plugins::Plugin {
            manifest,
            directory: std::path::PathBuf::new(),
        }];
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        assert!(request_launch(&mut s, "m0", &plugins, &tx, true));
        match rx.try_recv() {
            Ok(WsCommand::SendQuery { query_id, sql }) => {
                assert_eq!(query_id, "module_start");
                let payload: serde_json::Value = serde_json::from_str(&sql).unwrap();
                assert_eq!(payload["name"], "m0");
                assert_eq!(payload["force"], true);
            }
            other => panic!("expected module_start query, got {other:?}"),
        }
    }

    #[test]
    fn stale_out_of_order_module_list_stats_update_is_reordered_to_config() {
        let tmp = std::env::temp_dir().join(format!("ck-reorder-stats-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let path = tmp.join("config.json");
        std::fs::write(
            &path,
            r#"{"inputs":[{"name":"discord","priority":100}],"preprocessModules":[{"name":"clip","priority":100}],"inprocessModules":[{"name":"bravo","priority":100},{"name":"alpha","priority":100}],"postprocessModules":[{"name":"zebra","priority":100}]}"#,
        )
        .unwrap();

        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        // Simulate the older in-flight poll: pre-move ordering (alpha before
        // bravo) and an old position, arriving after the optimistic rewrite.
        let mut stale = crate::db::GlobalStats::default();
        stale.module_entries = vec![
            mk_module("alpha", "inprocess"),
            mk_module("bravo", "inprocess"),
            mk_module("clip", "preprocess"),
            mk_module("discord", "input"),
            mk_module("zebra", "postprocess"),
        ];
        apply_stats_update_with(&mut s, stale, |stats| {
            crate::supervisor::reorder_module_entries_at(Some(&path), stats)
        });
        let names: Vec<&str> = s
            .stats
            .module_entries
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["discord", "clip", "bravo", "alpha", "zebra"],
            "config ordering must win over an out-of-order in-flight poll"
        );
        // Module data survives the reorder.
        let bravo = s.stats.module_entries.iter().find(|m| m.name == "bravo").unwrap();
        assert_eq!(bravo.status, "connected");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
