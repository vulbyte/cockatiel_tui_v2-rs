use std::collections::HashMap;
use cockatiel_client::proto::*;

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct CredentialField {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub list: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModuleStatus {
    pub name: String,
    pub description: String,
    pub status: String,
    pub position: String,
    pub credentials: Vec<CredentialField>,
    pub credential_values: HashMap<String, String>,
    pub config_complete: bool,
    /// Engine-reported liveness (false once the probe window expired).
    pub alive: bool,
    /// Rolling average processing time (ms) for the module's last 8 messages,
    /// reported by the engine. `None` until it has completed a message.
    pub avg_ms: Option<f32>,
    /// Engine-reported round-trip latency (ms) for this module. `None` when
    /// missing, zero, or the module is offline/unknown.
    pub ping_ms: Option<u32>,
    /// Approximate resident memory of this TUI-managed module's process group,
    /// sampled from `ps`. `None` for external/untracked modules and before the
    /// first sample lands.
    pub ram_bytes: Option<u64>,
    /// Whether the module is set to start automatically (from its manifest).
    pub autostart: bool,
    /// Names of the profiles that contain this module (`module_list`'s
    /// `profiles`).
    pub profiles: Vec<String>,
    /// Per-profile display style (`module_list`'s `profile_styles`): profile
    /// name → (abbreviation, `#rrggbb` colour). Repeated identically on every
    /// row; empty when an older engine omits it.
    pub profile_styles: HashMap<String, (String, String)>,
    /// The engine's effective active profile (`module_list`'s `active_profile`).
    pub active_profile: String,
    /// Whether this module belongs to the effective active profile
    /// (`module_list`'s `in_active_profile`).
    pub in_active_profile: bool,
    /// Whether this module is a platform adapter (`module_list`'s `is_adapter`).
    /// Adapters are always-on and cannot be included/excluded in profiles.
    pub is_adapter: bool,
    /// Whether profiles cannot manage this module (adapter, control surface, or
    /// interactive terminal module). Rendered as `X` in profile columns.
    pub profile_locked: bool,
    /// Whether this module is a control surface (`module_list`'s `is_control`),
    /// grouped under [CONTROL] instead of the pipeline stages.
    pub is_control: bool,
    /// Whether the module is started only while a stream is live (from its
    /// manifest). The engine starts it while a stream is live and stops it when
    /// all streams end.
    pub live_only: bool,
    /// Whether the engine has a live child process for this module that has not
    /// yet connected — i.e. it is mid-build (a `cargo run` compile) or still
    /// starting up. Reported by `module_list`'s `building`.
    pub building: bool,
    /// Mid-build progress percentage (0-100) from `module_list`'s
    /// `build_percent`. `None` when the engine does not report it.
    pub build_percent: Option<u32>,
    /// The module's own semver, reported by the engine (`module_list`'s
    /// `version`). Empty when the engine does not know it.
    pub version: String,
    /// The module's git commit, reported by the engine (`module_list`'s
    /// `git_commit`). Empty when missing or null.
    pub git_commit: String,
    /// The setup/docs page declared by the module's manifest, reported by the
    /// engine (`module_list`'s `setup_url`). Empty when none is declared.
    /// Credential prompts use it as their clickable link.
    pub setup_url: String,
    /// The module's authority gate level (0=user, 1=sponsor, 2=mod, 3=admin,
    /// 4=owner), from its manifest.
    pub authority: u32,
    /// How much score a user must spend for the module to run on their
    /// message, from its manifest. 0 = free.
    pub price: u32,
    /// The minimum 0-1 rank a user needs for the module to run on their
    /// message, from its manifest. 0.0 = no rank requirement. Displayed as a
    /// tier name (see `rank_chart`).
    pub min_rank: f32,
    /// A module-provided chart colour, as a hex string (`#rrggbb`). Empty when
    /// the module does not advertise one; an invalid value falls back to the
    /// built-in platform colour.
    pub color: String,
    /// Base module name this module is derived from (`module_list`'s
    /// `derived_from`). `None` for a normal/base module.
    pub derived_from: Option<String>,
    /// Whether this row is a remote module alias (`module_list`'s
    /// `is_remote`). Remote aliases take their node's quaternion colour; local
    /// modules stay white in the module list.
    pub is_remote: bool,
}

/// One module profile reported by the engine's `profile_list` query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileStatus {
    pub name: String,
    /// `not_live` / `currently_live` are reserved and auto-selected; every
    /// other profile is operator-defined.
    pub reserved: bool,
    /// The profile's custom display abbreviation (`profile_list`'s `abbr`).
    pub abbr: String,
    /// The profile's display colour as `#rrggbb` (`profile_list`'s `color`).
    pub color: String,
    pub modules: Vec<String>,
}

/// One authority gate tier reported by the engine's `engine_info` query. The
/// engine owns the names and numeric values (user=0 … owner=4); an older engine
/// that does not report them falls back to [`default_authority_tiers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityTier {
    pub name: String,
    pub value: u32,
}

/// The built-in authority tiers, used until a new engine reports its own list
/// and whenever an older engine omits it.
pub fn default_authority_tiers() -> Vec<AuthorityTier> {
    ["user", "sponsor", "mod", "admin", "owner"]
        .iter()
        .enumerate()
        .map(|(value, name)| AuthorityTier {
            name: (*name).to_string(),
            value: value as u32,
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnectionInfo {
    pub ip: String,
    pub port: u16,
    pub pin: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserSummary {
    pub uuid7: String,
    pub username: String,
    pub is_sponsor: bool,
    pub is_moderator: bool,
    pub is_admin: bool,
    pub is_owner: bool,
    pub score: i32,
    pub merits: i32,
    pub demerits: i32,
    /// Channels as "platform:channel_id (handle)" display strings.
    pub channels: Vec<String>,
    pub flags: String,
    /// Lifetime score earned (never reduced by spending).
    pub total_score: i32,
    /// Chat messages this user has sent.
    pub messages_sent: i32,
    /// The user's numeric rank on the 0-1 scale (computed server-side by the
    /// user db). Numbers are for logic; tier NAMES come from the root
    /// `rank_chart.json`.
    pub rank: f32,
}

impl UserSummary {
    pub fn rank_tier(&self) -> String {
        crate::rank_chart::tier_name(self.rank)
    }
}

/// One row of the current-stream leaderboard, as reported by the
/// `stream-leaderboard` module and cached by the engine (`stream_leaderboard`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LeaderboardEntry {
    pub uuid: String,
    pub username: String,
    /// Points earned this stream (current score − first-seen score).
    pub earned: i32,
    /// The user's live total score as of the leaderboard snapshot. Kept in the
    /// wire model but NOT rendered: the top-users window always shows the
    /// user-db's authoritative score instead.
    #[allow(dead_code)]
    pub score: i32,
}

/// One held-for-review message from the engine's `audit_list` (the timeline's
/// `pipeline_status = 'audit'` rows). The engine's row carries the flags column
/// under the key `reason`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuditEntry {
    pub uuid7: String,
    pub platform: String,
    pub raw_message: String,
    pub user_uuid7: String,
    pub reason: String,
    /// When the message was persisted, epoch milliseconds. `None` when the
    /// engine could not read it (the column is nullable).
    pub persisted_at: Option<i64>,
}

/// Default `audit_limit`: how many held-for-audit rows the TUI asks the engine
/// for when the operator has not set one. Mirrors the audit-viewer module's
/// shipped default.
pub const DEFAULT_AUDIT_LIMIT: i32 = 100;

/// One platform adapter's report of applying the current stream control.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamControlStatusView {
    pub platform: String,
    pub revision: u64,
    pub ok: bool,
    pub message: String,
}

/// The operator's desired stream control (title / scheduled start / thumbnail)
/// plus each adapter's apply status, polled via `stream_schedule` and edited by
/// the stream-manager window via `stream_control`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamScheduleView {
    pub title: String,
    /// Scheduled start, epoch milliseconds. `0` = no schedule.
    pub scheduled_start_ms: i64,
    /// Local filesystem path to a thumbnail image.
    pub thumbnail_path: String,
    /// Bumped by the engine on every `stream_control` write.
    pub revision: u64,
    pub statuses: Vec<StreamControlStatusView>,
}

/// A single per-user key/value from the user DB (ban, timeout, name_color,
/// notes, ...). Stored as plain strings; the window renders known JSON shapes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserValue {
    pub key: String,
    pub value: String,
}

/// The span of time shown by the message chart.
///
/// `Secs(0)` is never produced by [`parse_chart_time`]; the engine's wire
/// contract uses `window_secs = 0` for all-time, represented here as [`All`].
/// [`All`]: ChartTime::All
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartTime {
    Secs(u64),
    All,
}

impl Default for ChartTime {
    fn default() -> Self {
        // 16 hours is the shipped chart window.
        ChartTime::Secs(16 * 3600)
    }
}

/// The preset ladder, ascending in duration with all-time last. Consumers sort
/// or cycle this order; it is the one place the preset values live.
pub const CHART_PRESETS: &[ChartTime] = &[
    ChartTime::Secs(5 * 60),
    ChartTime::Secs(30 * 60),
    ChartTime::Secs(60 * 60),
    ChartTime::Secs(4 * 3600),
    ChartTime::Secs(8 * 3600),
    ChartTime::Secs(16 * 3600),
    ChartTime::Secs(24 * 3600),
    ChartTime::Secs(7 * 24 * 3600),
    ChartTime::Secs(14 * 24 * 3600),
    ChartTime::Secs(30 * 24 * 3600),
    ChartTime::Secs(90 * 24 * 3600),
    ChartTime::Secs(365 * 24 * 3600),
    ChartTime::All,
];

impl ChartTime {
    /// Seconds on the wire; all-time is the engine's sentinel `0`.
    pub fn window_secs(self) -> u64 {
        match self {
            ChartTime::Secs(s) => s,
            ChartTime::All => 0,
        }
    }

    /// The friendly display label. Presets get their short ladder name; a
    /// custom duration is formatted from its seconds.
    pub fn label(self) -> String {
        match self {
            ChartTime::All => "all-time".to_string(),
            ChartTime::Secs(s) => preset_label(s)
                .map(|l| l.to_string())
                .unwrap_or_else(|| format_duration(s)),
        }
    }

    /// A narrower label for tight chrome (the pane title).
    pub fn short_label(self) -> String {
        match self {
            ChartTime::All => "all".to_string(),
            ChartTime::Secs(_) => self.label(),
        }
    }

    /// The next preset in the ladder, wrapping past all-time. A custom duration
    /// resolves to the next preset strictly longer than it (or all-time when it
    /// is already longer than the longest preset).
    pub fn next(self) -> ChartTime {
        if let Some(i) = CHART_PRESETS.iter().position(|p| *p == self) {
            return CHART_PRESETS[(i + 1) % CHART_PRESETS.len()];
        }
        let ChartTime::Secs(s) = self else {
            return CHART_PRESETS[0];
        };
        CHART_PRESETS
            .iter()
            .copied()
            .find(|p| matches!(p, ChartTime::Secs(ps) if *ps > s))
            .unwrap_or(ChartTime::All)
    }

    /// The previous preset in the ladder, wrapping before 5m to all-time. A
    /// custom duration resolves to the nearest preset strictly shorter than it
    /// (or all-time when it is shorter than the first preset).
    pub fn prev(self) -> ChartTime {
        if let Some(i) = CHART_PRESETS.iter().position(|p| *p == self) {
            return CHART_PRESETS[(i + CHART_PRESETS.len() - 1) % CHART_PRESETS.len()];
        }
        let ChartTime::Secs(s) = self else {
            return CHART_PRESETS[CHART_PRESETS.len() - 1];
        };
        CHART_PRESETS
            .iter()
            .rev()
            .copied()
            .find(|p| matches!(p, ChartTime::Secs(ps) if *ps < s))
            .unwrap_or(ChartTime::All)
    }
}

fn preset_label(secs: u64) -> Option<&'static str> {
    Some(match secs {
        300 => "5m",
        1_800 => "30m",
        3_600 => "1h",
        14_400 => "4h",
        28_800 => "8h",
        57_600 => "16h",
        86_400 => "24h",
        604_800 => "1w",
        1_209_600 => "2w",
        2_592_000 => "1mo",
        7_776_000 => "3mo",
        31_536_000 => "1y",
        _ => return None,
    })
}

/// Format a duration in seconds using the largest unit that divides it evenly.
fn format_duration(secs: u64) -> String {
    const UNITS: &[(u64, &str)] = &[
        (31_536_000, "y"),
        (2_592_000, "mo"),
        (604_800, "w"),
        (86_400, "d"),
        (3_600, "h"),
        (60, "m"),
        (1, "s"),
    ];
    if secs == 0 {
        return "0s".to_string();
    }
    for (unit, suffix) in UNITS {
        if secs.is_multiple_of(*unit) {
            return format!("{}{}", secs / unit, suffix);
        }
    }
    format!("{}s", secs)
}

/// Parse a chart window from operator input / config.
///
/// Units are case-insensitive and surrounding/interior spaces are ignored. A
/// bare integer means HOURS (`2` = 2h). `all`, `alltime` and `all-time` mean
/// all-time. Units: `s/sec/secs/second/seconds`, `mi/min/mins/minute/minutes`,
/// `h/hr/hrs/hour/hours`, `d/day/days`, `w/wk/wks/week/weeks`,
/// `mo/mon/mons/month/months` (30 days), `y/yr/yrs/year/years` (365 days).
/// Anything else is `None`.
pub fn parse_chart_time(s: &str) -> Option<ChartTime> {
    let compact: String = s
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    match compact.as_str() {
        "all" | "alltime" | "all-time" => return Some(ChartTime::All),
        _ => {}
    }

    let digits_end = compact
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_digit())
        .last()
        .map(|(i, c)| i + c.len_utf8())?;
    let (number, unit) = compact.split_at(digits_end);
    let n: u64 = number.parse().ok()?;
    if n == 0 {
        // A zero-length window is meaningless; reject it rather than silently
        // turning it into the engine's all-time sentinel.
        return None;
    }
    let multiplier: u64 = match unit {
        "" => 3_600, // a bare number is hours
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "mi" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
        "d" | "day" | "days" => 86_400,
        "w" | "wk" | "wks" | "week" | "weeks" => 604_800,
        "mo" | "mon" | "mons" | "month" | "months" => 2_592_000,
        "y" | "yr" | "yrs" | "year" | "years" => 31_536_000,
        _ => return None,
    };
    Some(ChartTime::Secs(n.saturating_mul(multiplier)))
}

/// One time bucket of a user's activity (`user_activity`), as reported by the
/// engine. Buckets are non-zero only; the window fills the domain from
/// `window_start_ms..window_end_ms` at `bucket_ms`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityBucket {
    pub bucket: i64,
    pub messages: i64,
    pub commands: i64,
    pub score: i64,
    pub merits: i64,
    pub demerits: i64,
    pub donations: i64,
}

/// A ban point event within a user's activity window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityBan {
    pub banned_at: i64,
    pub unbanned_at: i64,
    pub reason: String,
    pub issuer_uuid7: String,
}

/// A timeout point event within a user's activity window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityTimeout {
    pub issued_at: i64,
    pub duration_secs: i32,
    pub reason: String,
    pub issuer_uuid7: String,
}

/// The full activity drill-down for one user: the time-bucketed series plus the
/// ban/timeout point events in the same window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivitySeries {
    pub uuid7: String,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub bucket_ms: i64,
    pub series: Vec<ActivityBucket>,
    pub bans: Vec<ActivityBan>,
    pub timeouts: Vec<ActivityTimeout>,
}

/// One timeline event row, shared by `timeline_list` and `timeline_delete_audit`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimelineEvent {
    pub timeline_id_uuid7: String,
    pub event_type: i32,
    pub platform: String,
    pub raw_message: String,
    pub command: String,
    pub flags: String,
    pub user_uuid7: String,
    pub processed_message: String,
    pub error_message: String,
    pub persisted_at: i64,
    pub pipeline_status: String,
}

/// The per-kind event counts returned beside the `timeline_list` rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimelineCounts {
    pub total: u32,
    pub chat: u32,
    pub logs: u32,
    pub errors: u32,
    pub score: u32,
    pub audit: u32,
}

/// The result of a `timeline_cleanup` write: how many events were deleted and
/// the immutable audit row the engine created for it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CleanupResult {
    pub deleted: u32,
    pub cutoff_ms: i64,
    pub audit_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlobalStats {
    pub total_messages: u32,
    pub total_users: u32,
    pub total_commands: u32,
    pub platform_counts: HashMap<String, u32>,
    pub platform_errors: HashMap<String, u32>,
    /// Moderator-rejected audit holds, tracked separately from real failures so
    /// they stay visible without inflating `platform_errors`.
    pub audit_rejections: HashMap<String, u32>,
    pub chart_data: Vec<TimeBucket>,
    /// Every metric the engine's `stats_metrics` query reports, with its
    /// sources and total sample count. Drives the metrics graph selector.
    pub metrics: Vec<MetricInfo>,
    /// The most recent `stats_chart` series for the selected metric/source.
    pub metrics_chart: Option<MetricsChart>,
    /// Whether the chart window is showing the metrics graph instead of the
    /// message chart. Operator state, preserved across stats polls.
    pub metrics_mode: bool,
    /// Index into [`GlobalStats::metrics`] for the selected metric.
    pub metrics_selected: usize,
    /// The selected source within the current metric (`""` = first/aggregate).
    pub metrics_source: String,
    /// The span shown by the metrics graph (separate from `chart_time`).
    pub metrics_window: ChartTime,
    /// Bumped by the metrics viewer's `r` key so the poll-set diff fires the
    /// `stats_chart` query again even when the selection is unchanged.
    pub metrics_refresh: u32,
    /// Database targets from `db_info`, inspected by the database manager.
    pub db_targets: Vec<DbTargetInfo>,
    /// The last `db_cleanup_preview` answer (stats cleanup).
    pub db_preview: Option<DbCleanupPreview>,
    /// True once a `db_info` answer has been parsed this session.
    pub db_info_seen: bool,
    /// The selected chart span. Set by the operator/config, never overwritten
    /// by a stats response.
    pub chart_time: ChartTime,
    /// The engine's chart domain, epoch milliseconds. `chart_bucket_ms == 0`
    /// means the response carried no usable domain (older engine).
    pub chart_start_ms: i64,
    pub chart_end_ms: i64,
    pub chart_bucket_ms: i64,
    pub db_size_mb: f32,
    pub db_target_mb: u64,
    pub engine_status: String,
    /// The connected engine's crate version and git commit, from its one-shot
    /// `engine_info` response. Empty until the engine reports them (or after
    /// the engine is forgotten).
    pub engine_version: String,
    pub engine_git_commit: String,
    /// Authority gate tiers from `engine_info.authority_tiers` (name + numeric
    /// value). Defaults to the built-in user/sponsor/mod/admin/owner list.
    pub authority_tiers: Vec<AuthorityTier>,
    /// Approximate resident memory of the TUI-managed engine process group,
    /// sampled from `ps`. `None` when the engine is not managed by this TUI or
    /// before the first sample lands.
    pub engine_ram_bytes: Option<u64>,
    /// The operator removed the engine from this TUI (`Action::RemoveEngine`).
    ///
    /// NOT the same as `connected: false`, and it has to be a separate fact: a
    /// disconnected engine is coming back (the client reconnects on its own
    /// backoff), whereas a removed one is not — the client was told to stop and
    /// the TUI is running standalone. Without this flag the modules window
    /// would go on drawing a connection that no longer exists, and the row's
    /// actions would still be advertised.
    pub engine_removed: bool,
    pub module_entries: Vec<ModuleStatus>,
    /// Every module profile reported by `profile_list`, reserved first. The
    /// modules window's profiles dialog manages these.
    pub profiles: Vec<ProfileStatus>,
    /// The engine's effective active profile name (`profile_list`'s
    /// `effective_active`).
    pub active_profile: String,
    /// Per-module last-contact time (epoch ms), keyed by module name. Parsed
    /// from `module_list`'s `last_seen` and refreshed by the engine's 1s
    /// `engine_tick`. `None` means the module has never been contacted.
    pub module_last_seen: HashMap<String, Option<i64>>,
    /// The engine's clock from the latest `engine_tick` (epoch ms). Elapsed
    /// contact time is `last_tick_ms - last_seen_ms`, so it moves every tick
    /// without the TUI reading the local clock.
    pub last_tick_ms: Option<i64>,
    /// TUI config: keep the Last-contact timers advancing while the modules
    /// window is unfocused. When false, an unfocused window shows `…` instead.
    pub refresh_while_unfocused: bool,
    /// How many modules the engine expects (union of its config ordering
    /// lists), how many of those have a live session, and whether every
    /// expected module is up. Carried on each `module_list` row; the poll that
    /// already refreshes `module_entries` keeps these current.
    pub modules_configured: u32,
    pub modules_live: u32,
    pub modules_ready: bool,
    /// True once a `module_list` response has been parsed (even an empty one).
    pub module_list_seen: bool,
    /// Latched once the first full module load completes this session. The
    /// status bar uses this so a later manual module stop never re-shows the
    /// startup "loading modules x/y" indicator.
    pub modules_ever_ready: bool,
    pub connection: ConnectionInfo,
    /// Whether a backup DB is configured for the timeline and the user DB.
    pub timeline_backup: bool,
    pub userdb_backup: bool,
    /// Whether the engine's dispatch gate is holding the message backlog
    /// (`db_status`'s `pipeline_paused`, plus the `pipeline_set_paused`
    /// response). The engine boots paused, so this is the state that decides
    /// whether anything is being dispatched at all.
    ///
    /// Defaults to `true` because the engine's own default is to boot paused.
    /// Assuming the opposite is the one failure direction that matters here:
    /// before the first `db_status` poll lands (up to 2s after connect) a
    /// `false` default would hide the PAUSED badge, and the operator's first
    /// `p` press would then be derived from the wrong belief and send
    /// `{"paused": true}` — a no-op against an already-paused engine, so the
    /// press that is supposed to start the system does nothing and looks
    /// broken. A `true` default can only over-report for that same 2s, and it
    /// over-reports the state that is actually true.
    pub pipeline_paused: bool,
    /// Whether the engine considers ANY channel live right now (the effective
    /// value from `stream_live`, after the manual override). Drives the `o`
    /// stream-live toggle.
    pub stream_live: bool,
    /// The engine's manual stream-liveness override (`stream_live`'s
    /// `manual_override`), or `None` when auto-detecting from adapters.
    pub stream_manual_override: Option<bool>,
    /// A missing required dependency the engine is BLOCKED on (`db_status`'s
    /// `blocked_reason`: `"user_db"` / `"timeline_db"`). While set, dispatch is
    /// held exactly like a pause, but the modules window shows BLOCKED instead
    /// of PAUSED so the operator knows the cause.
    pub blocked_reason: Option<String>,
    /// Whether the engine will open the gate by itself once the block clears
    /// (`db_status`'s `resume_when_unblocked`). Drives the badge wording:
    /// "will resume on clear" vs "will stay paused after clear".
    pub resume_when_unblocked: bool,
    /// Redraw tick driving the PAUSED indicator's blink phase (see
    /// [`crate::app::pause_flash_on`]). Advanced by the draw loop, not by the
    /// engine: it lives in stats because that is the only per-frame channel
    /// every window's `render` already receives.
    pub pause_flash_tick: u32,
    /// The user database, polled via `userdb_list_users` and rendered by the
    /// detached users window. Sorted by the engine (score DESC).
    pub users: Vec<UserSummary>,
    /// The most recently fetched user detail (`userdb_get_user`).
    pub user_detail: Option<UserSummary>,
    /// uuid7 that `user_detail` belongs to.
    pub user_detail_for: Option<String>,
    /// Monotonic counter bumped on every `userdb_get_user` response, so the
    /// users window can tell a fresh detail from a stale one.
    pub user_detail_epoch: u64,
    /// Per-user values (`userdb_list_user_values`), e.g. ban/timeout/notes.
    pub user_values: Vec<UserValue>,
    /// Monotonic counter bumped on every `userdb_list_user_values` response
    /// (and on a successful `userdb_write_user_value`).
    pub user_values_epoch: u64,
    /// The last userdb error surfaced to the window (query failures, denials).
    pub user_last_error: Option<String>,
    /// The current-stream leaderboard, polled via `stream_leaderboard` (the
    /// `stream-leaderboard` module's cached report). Ranked by points earned
    /// this stream, highest first.
    pub leaderboard: Vec<LeaderboardEntry>,
    /// The desired stream control + adapter statuses, polled via
    /// `stream_schedule`. Edited by the stream-manager window.
    pub stream_schedule: StreamScheduleView,
    /// Held-for-review messages, polled via `audit_list` (TUI-only). Rendered
    /// and acted on by the audit window.
    pub audit_entries: Vec<AuditEntry>,
    /// Monotonic counter bumped on every `audit_list` response, so the audit
    /// window can tell "no held messages" from "not loaded yet".
    pub audit_epoch: u64,
    /// The activity drill-down for the currently-viewed user (`user_activity`).
    /// Fetched on demand from the user-management window; `activity_for` names
    /// the uuid7 the series belongs to and `activity_epoch` bumps so the window
    /// can tell "fresh data" from "not loaded / stale".
    pub activity: Option<ActivitySeries>,
    pub activity_for: Option<String>,
    pub activity_epoch: u64,
    /// Timeline events + per-kind counts, fetched on demand via `timeline_list`.
    pub timeline_events: Vec<TimelineEvent>,
    pub timeline_counts: TimelineCounts,
    pub timeline_epoch: u64,
    /// The most recent `timeline_cleanup` response (deleted count + audit id).
    pub cleanup_result: Option<CleanupResult>,
    /// Immutable delete_audit rows (`timeline_delete_audit`).
    pub delete_audit: Vec<TimelineEvent>,
    pub delete_audit_epoch: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimeBucket {
    pub timestamp: u64,
    pub counts: HashMap<String, u32>,
}

/// One row of the engine's `stats_metrics` answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricInfo {
    pub metric: String,
    pub sources: Vec<String>,
    pub samples: u32,
    /// The newest sample value, as reported by `stats_metrics`.
    pub latest: f64,
    /// Epoch-ms timestamp of that newest sample (0 = unknown).
    pub latest_ms: i64,
}

/// One bucket of a `stats_chart` series. `t_ms` is the bucket's epoch-ms
/// timestamp; the average/min/max are over the samples in that bucket.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricPoint {
    pub bucket: u32,
    pub t_ms: i64,
    pub avg: f32,
    pub max: f32,
    pub min: f32,
    pub n: u32,
}

/// A full `stats_chart` answer for a metric/source/window selection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricsChart {
    pub metric: String,
    pub source: String,
    pub window_secs: u32,
    pub buckets: u32,
    pub bucket_ms: i64,
    pub start_ms: i64,
    pub series: Vec<MetricPoint>,
}

/// The stats-database detail carried on a `db_info` target.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DbStatsDetail {
    pub samples: u32,
    pub oldest_ms: i64,
    pub newest_ms: i64,
    pub metrics: u32,
    pub retention_ms: i64,
}

/// One database target from `db_info`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DbTargetInfo {
    pub id: String,
    pub label: String,
    pub path: String,
    pub exists: bool,
    pub size_bytes: u64,
    pub detail: Option<DbStatsDetail>,
}

/// The result of a `db_cleanup_preview` query: how many rows would be removed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DbCleanupPreview {
    pub target: String,
    pub older_than_days: u32,
    pub count: u32,
}

impl Default for GlobalStats {
    fn default() -> Self {
        Self {
            total_messages: 0,
            total_users: 0,
            total_commands: 0,
            platform_counts: HashMap::new(),
            platform_errors: HashMap::new(),
            audit_rejections: HashMap::new(),
            chart_data: Vec::new(),
            metrics: Vec::new(),
            metrics_chart: None,
            metrics_mode: false,
            metrics_selected: 0,
            metrics_source: String::new(),
            metrics_window: ChartTime::default(),
            metrics_refresh: 0,
            db_targets: Vec::new(),
            db_preview: None,
            db_info_seen: false,
            chart_time: ChartTime::default(),
            chart_start_ms: 0,
            chart_end_ms: 0,
            chart_bucket_ms: 0,
            db_size_mb: 0.0,
            db_target_mb: 50,
            engine_status: "disconnected".to_string(),
            engine_version: String::new(),
            engine_git_commit: String::new(),
            authority_tiers: default_authority_tiers(),
            engine_ram_bytes: None,
            engine_removed: false,
            module_entries: Vec::new(),
            profiles: Vec::new(),
            active_profile: "auto".to_string(),
            module_last_seen: HashMap::new(),
            last_tick_ms: None,
            refresh_while_unfocused: true,
            modules_configured: 0,
            modules_live: 0,
            modules_ready: true,
            module_list_seen: false,
            modules_ever_ready: false,
            connection: ConnectionInfo::default(),
            timeline_backup: false,
            userdb_backup: false,
            pipeline_paused: true,
            stream_live: false,
            stream_manual_override: None,
            blocked_reason: None,
            resume_when_unblocked: false,
            pause_flash_tick: 0,
            users: Vec::new(),
            user_detail: None,
            user_detail_for: None,
            user_detail_epoch: 0,
            user_values: Vec::new(),
            user_values_epoch: 0,
            user_last_error: None,
            leaderboard: Vec::new(),
            stream_schedule: StreamScheduleView::default(),
            audit_entries: Vec::new(),
            audit_epoch: 0,
            activity: None,
            activity_for: None,
            activity_epoch: 0,
            timeline_events: Vec::new(),
            timeline_counts: TimelineCounts::default(),
            timeline_epoch: 0,
            cleanup_result: None,
            delete_audit: Vec::new(),
            delete_audit_epoch: 0,
        }
    }
}

impl GlobalStats {
    /// Forget everything the TUI learned from the ENGINE: its connection
    /// details, its status, the pause state, and every statistic it reported —
    /// the database sizes, the module list, the platform counts, the message
    /// totals, the chart, and the user-database cache (which only ever arrives
    /// through the engine's query surface).
    ///
    /// TUI-side only, deliberately. The engine's own `config.json` / `.env` are
    /// the operator's settings and are NOT touched: the config editor still
    /// points at that directory, and the operator may well re-attach or
    /// relaunch. "Remove the engine" means this TUI stops pretending it has one.
    ///
    /// `pause_flash_tick` is carried across because it is the DRAW LOOP's clock
    /// and not the engine's — resetting it would restart the PAUSED blink's
    /// phase from a row that is no longer on screen.
    ///
    /// What is deliberately NOT cleared is `AppState::module_runs`: those are
    /// the supervisor's own process statuses, and the modules they describe are
    /// still running under the TUI. Dropping them would make a locally-launched
    /// module that dies while the engine is gone crash SILENTLY (the monitor
    /// reads that map to decide whether a death was a crash).
    /// Apply one engine heartbeat: advance the engine clock and record every
    /// module's last-contact time, keyed by name. Modules absent from the tick
    /// keep their previous value.
    pub fn apply_engine_tick(&mut self, now_ms: i64, modules: &[ModuleLastSeen]) {
        self.last_tick_ms = Some(now_ms);
        for module in modules {
            self.module_last_seen
                .insert(module.module_name.clone(), Some(module.last_seen_ms));
        }
    }

    /// The last time `name` was contacted (epoch ms), or `None` if it never
    /// was or the engine has not reported it yet.
    pub fn last_seen_for(&self, name: &str) -> Option<i64> {
        self.module_last_seen.get(name).copied().flatten()
    }

    /// The metric currently selected in the metrics graph, if any.
    pub fn selected_metric(&self) -> Option<&MetricInfo> {
        self.metrics.get(self.metrics_selected)
    }

    /// The source to chart for `metric`. An empty `metrics_source` (or one not
    /// offered by the metric) resolves to the metric's first source.
    pub fn metric_source_for(&self, metric: &MetricInfo) -> String {
        if !self.metrics_source.is_empty()
            && metric.sources.iter().any(|s| s == &self.metrics_source)
        {
            self.metrics_source.clone()
        } else {
            metric.sources.first().cloned().unwrap_or_default()
        }
    }

    pub fn forget_engine(&mut self) {
        let blink = self.pause_flash_tick;
        // The selected chart span belongs to the OPERATOR, not the engine: the
        // same choice must survive a remove/re-attach. Everything else the
        // chart showed goes with the engine.
        let chart_time = self.chart_time;
        let refresh_while_unfocused = self.refresh_while_unfocused;
        *self = GlobalStats {
            engine_removed: true,
            chart_time,
            refresh_while_unfocused,
            // Back to the safe default rather than to whatever the last poll
            // said. With no engine we know nothing, `paused` defaults to true
            // for exactly that reason (see the field doc), and the badge is
            // already hidden by `connected == false` — so this can only
            // over-report the state a fresh engine would boot into.
            pipeline_paused: true,
            pause_flash_tick: blink,
            ..Default::default()
        };
    }
}

pub fn parse_query_result(result: &DatabaseQueryResult) -> Option<Vec<HashMap<String, serde_json::Value>>> {
    if !result.success {
        return None;
    }
    let blob = String::from_utf8_lossy(&result.result_blob);
    serde_json::from_str(&blob).ok()
}

pub fn update_stats_from_query(stats: &mut GlobalStats, query_id: &str, result: &DatabaseQueryResult) {
    // db_status is a JSON object (not a row array), so parse it directly.
    if query_id == "db_status" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.timeline_backup = v.get("timeline_backup").and_then(|b| b.as_bool()).unwrap_or(false);
            stats.userdb_backup = v.get("userdb_backup").and_then(|b| b.as_bool()).unwrap_or(false);
            // A keyless blob keeps the belief we already hold rather than
            // resetting it. The two backup flags are safe to default to false
            // because a false reading only withholds a warning, but flipping
            // the pause flag to false on absent data would hide the PAUSED
            // badge and re-break the first `p` press — the dangerous direction
            // again. The engine always sends the key, so this only guards a
            // shape change.
            stats.pipeline_paused = v
                .get("pipeline_paused")
                .and_then(|b| b.as_bool())
                .unwrap_or(stats.pipeline_paused);
            // A missing/`null` reason means "not blocked". Unlike the pause
            // flag, an absent key must CLEAR a stale block (the engine always
            // sends the key), so a dependency that came back stops showing
            // BLOCKED rather than sticking forever.
            stats.blocked_reason = v
                .get("blocked_reason")
                .and_then(|b| b.as_str())
                .map(|s| s.to_string());
            stats.resume_when_unblocked = v
                .get("resume_when_unblocked")
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            // The timeline DB size + target drive the NEAR-LIMIT warning in the
            // modules window. They were previously declared on `GlobalStats` but
            // NEVER parsed, so `db_size_mb` stayed 0.0 and the warning was dead
            // code. Keep the last value when a field is absent.
            stats.db_size_mb = v
                .get("timeline_db_size_bytes")
                .and_then(|b| b.as_u64())
                .map(|bytes| bytes as f32 / 1_048_576.0)
                .unwrap_or(stats.db_size_mb);
            stats.db_target_mb = v
                .get("timeline_db_target_mb")
                .and_then(|b| b.as_u64())
                .unwrap_or(stats.db_target_mb);
        }
        return;
    }
    // stream_live is a JSON object: the aggregate liveness + manual override.
    if query_id == "stream_live" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.stream_live = v.get("live").and_then(|b| b.as_bool()).unwrap_or(stats.stream_live);
            stats.stream_manual_override = match v.get("manual_override") {
                Some(serde_json::Value::Bool(b)) => Some(*b),
                _ => None,
            };
        }
        return;
    }
    // profile_list is a JSON object: the active/effective profile and every
    // profile with its module membership.
    if query_id == "profile_list" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.active_profile = v
                .get("effective_active")
                .and_then(|x| x.as_str())
                .or_else(|| v.get("active").and_then(|x| x.as_str()))
                .unwrap_or("auto")
                .to_string();
            stats.profiles = v
                .get("profiles")
                .and_then(|x| x.as_array())
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| {
                            let name = row.get("name")?.as_str()?.to_string();
                            let reserved = row
                                .get("reserved")
                                .and_then(|b| b.as_bool())
                                .unwrap_or(false);
                            let modules = row
                                .get("modules")
                                .and_then(|m| m.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|s| s.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default();
                            let abbr = row
                                .get("abbr")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            let color = row
                                .get("color")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            Some(ProfileStatus {
                                name,
                                reserved,
                                abbr,
                                color,
                                modules,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        return;
    }
    // engine_info is the one-shot build identity read on every (re)connect.
    // Absent fields stay empty rather than guessing; the logo window renders
    // `Engine: unknown` until a version arrives.
    if query_id == "engine_info" {
        if result.success {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
                stats.engine_version = v
                    .get("version")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                stats.engine_git_commit = v
                    .get("git_commit")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                // A new engine reports the authority ladder it compares
                // against. An old engine omits it, so fall back to the built-in
                // list rather than leaving the permissions popup empty.
                let tiers: Vec<AuthorityTier> = v
                    .get("authority_tiers")
                    .and_then(|x| x.as_array())
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|row| {
                                let name = row.get("name")?.as_str()?.to_string();
                                let value = row.get("value")?.as_u64()? as u32;
                                Some(AuthorityTier { name, value })
                            })
                            .collect()
                    })
                    .filter(|tiers: &Vec<AuthorityTier>| !tiers.is_empty())
                    .unwrap_or_else(default_authority_tiers);
                stats.authority_tiers = tiers;
            }
        }
        return;
    }
    // The pause toggle's own response. Adopt the engine's reported state rather
    // than assuming the toggle took: the gate is idempotent, so a re-toggle
    // answers `changed: false` and leaves the state where it was. A failure
    // (e.g. the control-surface denial) is left to the 2s db_status poll to
    // correct, so the UI can never drift from the engine for longer than a poll.
    if query_id == "pipeline_set_paused" {
        if result.success {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
                stats.pipeline_paused = v
                    .get("paused")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(stats.pipeline_paused);
                // The engine answers a blocked resume with the block still set
                // and the deferred intent recorded, so adopt both rather than
                // assuming the toggle opened the gate.
                stats.blocked_reason = v
                    .get("blocked_reason")
                    .and_then(|b| b.as_str())
                    .map(|s| s.to_string());
                stats.resume_when_unblocked = v
                    .get("resume_when_unblocked")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
            }
        }
        return;
    }
    // userdb_* responses carry the engine's JSON envelope
    // {success, error, user, users, message, value, values} — not SQL rows.
    if query_id.starts_with("userdb_") {
        if !result.success {
            stats.user_last_error = if result.error.is_empty() {
                Some(format!("userdb {} failed", query_id))
            } else {
                Some(result.error.clone())
            };
            return;
        }
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            let success = v.get("success").and_then(|b| b.as_bool()).unwrap_or(false);
            if !success {
                stats.user_last_error = v
                    .get("error")
                    .and_then(|e| e.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| Some(format!("userdb {} failed", query_id)));
            } else {
                stats.user_last_error = None;
                match query_id {
                    "userdb_list_users" => {
                        stats.users = v
                            .get("users")
                            .and_then(|a| a.as_array())
                            .map(|arr| arr.iter().filter_map(parse_user).collect())
                            .unwrap_or_default();
                    }
                    "userdb_list_user_values" => {
                        stats.user_values = v
                            .get("values")
                            .and_then(|a| a.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|x| {
                                        let key = x.get("key").and_then(|k| k.as_str())?.to_string();
                                        let value = x.get("value").and_then(|k| k.as_str()).unwrap_or("").to_string();
                                        Some(UserValue { key, value })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        stats.user_values_epoch = stats.user_values_epoch.wrapping_add(1);
                    }
                    "userdb_write_user_value" => {
                        // Upsert the written value (e.g. notes) into the local view.
                        if let Some(val) = v.get("value").and_then(|x| x.as_object()) {
                            if let (Some(k), Some(value)) = (
                                val.get("key").and_then(|k| k.as_str()),
                                val.get("value").and_then(|k| k.as_str()),
                            ) {
                                if let Some(existing) = stats.user_values.iter_mut().find(|uv| uv.key == k) {
                                    existing.value = value.to_string();
                                } else {
                                    stats.user_values.push(UserValue {
                                        key: k.to_string(),
                                        value: value.to_string(),
                                    });
                                }
                                stats.user_values_epoch = stats.user_values_epoch.wrapping_add(1);
                            }
                        }
                    }
                    _ => {}
                }
                // Any userdb response that returns the updated user object
                // (score/roles/flags mutations, get_user) refreshes the view.
                if let Some(u) = v.get("user").and_then(parse_user) {
                    apply_user(stats, u);
                    stats.user_detail_epoch = stats.user_detail_epoch.wrapping_add(1);
                }
            }
        }
        return;
    }
    // stream_leaderboard is the engine's cached copy of the stream-leaderboard
    // module's report: { "entries": [ {uuid, username, earned, score}, ... ] }.
    if query_id == "stream_leaderboard" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.leaderboard = v
                .get("entries")
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            let uuid = e.get("uuid").and_then(|x| x.as_str())?.to_string();
                            Some(LeaderboardEntry {
                                uuid,
                                username: e
                                    .get("username")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                earned: e.get("earned").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
                                score: e.get("score").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        return;
    }
    // stream_schedule (the poll) and stream_control (a write's echo) share one
    // shape: { title, scheduled_start_ms, thumbnail_path, revision, statuses }.
    if (query_id == "stream_schedule" || query_id == "stream_control") && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.stream_schedule = parse_stream_schedule(&v);
        }
        return;
    }
    // audit_list is a plain JSON array of held-for-audit rows (the engine's
    // timeline `pipeline_status = 'audit'` set), not an envelope. Parsed here so
    // the audit window renders straight from `GlobalStats`, like the leaderboard.
    if query_id == "audit_list" && result.success {
        if let Some(rows) = parse_query_result(result) {
            stats.audit_entries = rows
                .iter()
                .map(|r| AuditEntry {
                    uuid7: r.get("uuid7").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    platform: r.get("platform").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    raw_message: r.get("raw_message").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    user_uuid7: r.get("user_uuid7").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    reason: r.get("reason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    persisted_at: r.get("persisted_at").and_then(|v| v.as_i64()),
                })
                .collect();
            stats.audit_epoch = stats.audit_epoch.wrapping_add(1);
        }
        return;
    }
    // user_activity is the user-management drill-down: a JSON object with the
    // time-bucketed series and ban/timeout point events for one user. Fetched
    // on demand; never part of the 2s poll.
    if query_id == "user_activity" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.activity = parse_activity_series(&v);
            stats.activity_for = v.get("uuid7").and_then(|x| x.as_str()).map(|s| s.to_string());
            stats.activity_epoch = stats.activity_epoch.wrapping_add(1);
        }
        return;
    }
    // timeline_list: `{ "events": [ ... ], "counts": { ... } }`. Fetched on
    // demand (the timeline window opens / presses `r`); never on the poll.
    if query_id == "timeline_list" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.timeline_events = parse_timeline_events(v.get("events"));
            stats.timeline_counts = parse_timeline_counts(v.get("counts"));
            stats.timeline_epoch = stats.timeline_epoch.wrapping_add(1);
        }
        return;
    }
    // timeline_cleanup: `{ "deleted": N, "cutoff_ms": N, "audit_id": "..." }`.
    if query_id == "timeline_cleanup" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.cleanup_result = Some(CleanupResult {
                deleted: v.get("deleted").and_then(|x| x.as_u64()).map(|x| x as u32).unwrap_or(0),
                cutoff_ms: v.get("cutoff_ms").and_then(|x| x.as_i64()).unwrap_or(0),
                audit_id: v.get("audit_id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            });
        }
        return;
    }
    // timeline_delete_audit: a plain JSON array of delete_audit event rows.
    if query_id == "timeline_delete_audit" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.delete_audit = parse_timeline_events(Some(&v));
            stats.delete_audit_epoch = stats.delete_audit_epoch.wrapping_add(1);
        }
        return;
    }
    // stats is a JSON object (not a row array) from the engine's Phase-2
    // `stats` op: all timeline aggregates in one response.
    if query_id == "stats" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.total_messages = v.get("total_messages").and_then(|x| x.as_u64()).map(|x| x as u32).unwrap_or(0);
            stats.total_users = v.get("total_users").and_then(|x| x.as_u64()).map(|x| x as u32).unwrap_or(0);
            stats.total_commands = v.get("total_commands").and_then(|x| x.as_u64()).map(|x| x as u32).unwrap_or(0);
            stats.platform_counts.clear();
            if let Some(arr) = v.get("platform_counts").and_then(|x| x.as_array()) {
                for row in arr {
                    if let (Some(platform), Some(count)) = (
                        row.get("platform").and_then(|x| x.as_str()),
                        row.get("n").and_then(|x| x.as_u64()).map(|x| x as u32),
                    ) {
                        stats.platform_counts.insert(platform.to_string(), count);
                    }
                }
            }
            stats.platform_errors.clear();
            if let Some(arr) = v.get("platform_errors").and_then(|x| x.as_array()) {
                for row in arr {
                    if let (Some(platform), Some(count)) = (
                        row.get("platform").and_then(|x| x.as_str()),
                        row.get("n").and_then(|x| x.as_u64()).map(|x| x as u32),
                    ) {
                        stats.platform_errors.insert(platform.to_string(), count);
                    }
                }
            }
            stats.audit_rejections.clear();
            if let Some(arr) = v.get("audit_rejections").and_then(|x| x.as_array()) {
                for row in arr {
                    if let (Some(platform), Some(count)) = (
                        row.get("platform").and_then(|x| x.as_str()),
                        row.get("n").and_then(|x| x.as_u64()).map(|x| x as u32),
                    ) {
                        stats.audit_rejections.insert(platform.to_string(), count);
                    }
                }
            }
            // The engine's chart domain, returned beside `chart_data`. A
            // response without them (older engine) keeps the last known domain.
            stats.chart_start_ms = v
                .get("chart_start_ms")
                .and_then(|x| x.as_i64())
                .unwrap_or(stats.chart_start_ms);
            stats.chart_end_ms = v
                .get("chart_end_ms")
                .and_then(|x| x.as_i64())
                .unwrap_or(stats.chart_end_ms);
            stats.chart_bucket_ms = v
                .get("chart_bucket_ms")
                .and_then(|x| x.as_i64())
                .unwrap_or(stats.chart_bucket_ms);
            stats.chart_data.clear();
            if let Some(arr) = v.get("chart_data").and_then(|x| x.as_array()) {
                let mut buckets: HashMap<i64, TimeBucket> = HashMap::new();
                for row in arr {
                    if let (Some(bucket_ts), Some(platform), Some(count)) = (
                        row.get("bucket").and_then(|x| x.as_i64()),
                        row.get("platform").and_then(|x| x.as_str()),
                        row.get("n").and_then(|x| x.as_u64()).map(|x| x as u32),
                    ) {
                        let entry = buckets.entry(bucket_ts).or_insert_with(|| TimeBucket {
                            timestamp: bucket_ts as u64,
                            counts: HashMap::new(),
                        });
                        entry.counts.insert(platform.to_string(), count);
                    }
                }
                let mut chart_data: Vec<TimeBucket> = buckets.into_values().collect();
                chart_data.sort_by_key(|b| b.timestamp);
                stats.chart_data = chart_data;
            }
        }
        return;
    }
    // stats_metrics is a JSON array of {metric, sources, samples}.
    if query_id == "stats_metrics" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            if let Some(arr) = v.as_array() {
                stats.metrics = arr
                    .iter()
                    .filter_map(|row| {
                        let metric = row.get("metric")?.as_str()?.to_string();
                        let sources = row
                            .get("sources")
                            .and_then(|s| s.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                            .unwrap_or_default();
                        let samples = row
                            .get("samples")
                            .and_then(|n| n.as_u64())
                            .map(|n| n.min(u32::MAX as u64) as u32)
                            .unwrap_or(0);
                        let latest = row
                            .get("latest")
                            .and_then(|n| n.as_f64())
                            .unwrap_or(0.0);
                        let latest_ms = row
                            .get("latest_ms")
                            .and_then(|n| n.as_i64())
                            .unwrap_or(0);
                        Some(MetricInfo { metric, sources, samples, latest, latest_ms })
                    })
                    .collect();
                if stats.metrics_selected >= stats.metrics.len() {
                    stats.metrics_selected = stats.metrics.len().saturating_sub(1);
                }
            }
        }
        return;
    }
    // stats_chart is a JSON object with the aggregated series.
    if query_id == "stats_chart" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            let series = v
                .get("series")
                .and_then(|s| s.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|row| {
                            MetricPoint {
                                bucket: row
                                    .get("bucket")
                                    .and_then(|n| n.as_u64())
                                    .map(|n| n.min(u32::MAX as u64) as u32)
                                    .unwrap_or(0),
                                t_ms: row.get("t_ms").and_then(|n| n.as_i64()).unwrap_or(0),
                                avg: row.get("avg").and_then(|n| n.as_f64()).unwrap_or(0.0) as f32,
                                max: row.get("max").and_then(|n| n.as_f64()).unwrap_or(0.0) as f32,
                                min: row.get("min").and_then(|n| n.as_f64()).unwrap_or(0.0) as f32,
                                n: row
                                    .get("n")
                                    .and_then(|n| n.as_u64())
                                    .map(|n| n.min(u32::MAX as u64) as u32)
                                    .unwrap_or(0),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            stats.metrics_chart = Some(MetricsChart {
                metric: v.get("metric").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                source: v.get("source").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                window_secs: v
                    .get("window_secs")
                    .and_then(|n| n.as_u64())
                    .map(|n| n.min(u32::MAX as u64) as u32)
                    .unwrap_or(0),
                buckets: v
                    .get("buckets")
                    .and_then(|n| n.as_u64())
                    .map(|n| n.min(u32::MAX as u64) as u32)
                    .unwrap_or(0),
                bucket_ms: v.get("bucket_ms").and_then(|n| n.as_i64()).unwrap_or(0),
                start_ms: v.get("start_ms").and_then(|n| n.as_i64()).unwrap_or(0),
                series,
            });
        }
        return;
    }
    // db_info lists the managed database targets.
    if query_id == "db_info" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.db_targets = v
                .get("targets")
                .and_then(|t| t.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|row| {
                            let id = row.get("id")?.as_str()?.to_string();
                            let detail = row.get("info").map(|info| DbStatsDetail {
                                samples: info
                                    .get("samples")
                                    .and_then(|n| n.as_u64())
                                    .map(|n| n.min(u32::MAX as u64) as u32)
                                    .unwrap_or(0),
                                oldest_ms: info.get("oldest_ms").and_then(|n| n.as_i64()).unwrap_or(0),
                                newest_ms: info.get("newest_ms").and_then(|n| n.as_i64()).unwrap_or(0),
                                metrics: info
                                    .get("metrics")
                                    .and_then(|n| n.as_u64())
                                    .map(|n| n.min(u32::MAX as u64) as u32)
                                    .unwrap_or(0),
                                retention_ms: info
                                    .get("retention_ms")
                                    .and_then(|n| n.as_i64())
                                    .unwrap_or(0),
                            });
                            Some(DbTargetInfo {
                                id,
                                label: row.get("label").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                path: row.get("path").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                exists: row.get("exists").and_then(|x| x.as_bool()).unwrap_or(false),
                                size_bytes: row.get("size_bytes").and_then(|n| n.as_u64()).unwrap_or(0),
                                detail,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            stats.db_info_seen = true;
        }
        return;
    }
    // db_cleanup_preview is a JSON object: how many rows a cleanup would delete.
    if query_id == "db_cleanup_preview" && result.success {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&result.result_blob) {
            stats.db_preview = Some(DbCleanupPreview {
                target: v.get("target").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                older_than_days: v
                    .get("older_than_days")
                    .and_then(|n| n.as_u64())
                    .map(|n| n.min(u32::MAX as u64) as u32)
                    .unwrap_or(0),
                count: v
                    .get("count")
                    .and_then(|n| n.as_u64())
                    .map(|n| n.min(u32::MAX as u64) as u32)
                    .unwrap_or(0),
            });
        }
        return;
    }
    // A successful cleanup invalidates the preview count.
    if query_id == "db_cleanup" {
        if result.success {
            stats.db_preview = None;
        }
        return;
    }
    if let Some(rows) = parse_query_result(result) {
        if query_id == "module_list" {
                stats.module_list_seen = true;
                stats.module_entries.clear();
                stats.module_last_seen.clear();
                // The aggregate is repeated on every row (the engine keeps
                // `module_list` an array for its other consumers); an empty
                // list means nothing is configured, which is ready by
                // definition.
                let summary = rows.first();
                stats.modules_configured = summary
                    .and_then(|r| r.get("modules_configured"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .unwrap_or(0);
                stats.modules_live = summary
                    .and_then(|r| r.get("modules_live"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .unwrap_or(0);
                stats.modules_ready = summary
                    .and_then(|r| r.get("modules_ready"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(stats.modules_live >= stats.modules_configured);
                if stats.modules_ready {
                    stats.modules_ever_ready = true;
                }
                for row in &rows {
                    if let Some(name) = row.get("name").and_then(|v| v.as_str()) {
                        let description = row.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let connected_at = row.get("connected_at").and_then(|v| v.as_i64());
                        let shutdown_at = row.get("shutdown_at").and_then(|v| v.as_i64());
                        let position = row.get("position").and_then(|v| v.as_str()).unwrap_or("unknown");
                        // The engine reports a live child that hasn't connected
                        // yet as "building" (a compile, or still starting up).
                        let building = row.get("building").and_then(|v| v.as_bool()).unwrap_or(false);
                        let build_percent = row
                            .get("build_percent")
                            .and_then(|v| v.as_u64())
                            .map(|v| v.min(100) as u32);

                        // A session is: offline if it never connected, connected if
                        // it connected and has NOT cleanly shut down (the engine sets
                        // shutdown_at on every disconnect), and disconnected otherwise.
                        // NOTE: do NOT treat a long-lived connection as "crashed" —
                        // a live session has connected_at but no shutdown_at.
                        let status = if building && connected_at.is_none() {
                            "building".to_string()
                        } else {
                            match (connected_at, shutdown_at) {
                                (None, _) => "offline".to_string(),
                                (Some(_), Some(_)) => "disconnected".to_string(),
                                (Some(_), None) => "connected".to_string(),
                            }
                        };

                        let credentials: Vec<CredentialField> = row
                            .get("credentials")
                            .and_then(|v| serde_json::from_value::<Vec<CredentialField>>(v.clone()).ok())
                            .unwrap_or_default();
                        let credential_values: HashMap<String, String> = row
                            .get("credential_values")
                            .and_then(|v| v.as_object())
                            .map(|obj| {
                                obj.iter()
                                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let config_complete = row.get("config_complete").and_then(|v| v.as_bool()).unwrap_or(false);
                        let alive = row.get("alive").and_then(|v| v.as_bool()).unwrap_or(true);
                        let avg_ms = row.get("avg_ms").and_then(|v| v.as_f64()).map(|f| f as f32);
                        let ping_ms = row
                            .get("ping_ms")
                            .and_then(|v| v.as_u64())
                            .filter(|v| *v > 0)
                            .map(|v| v.min(u32::MAX as u64) as u32);
                        let ram_bytes = row.get("ram_bytes").and_then(|v| v.as_u64());
                        let autostart = row.get("autostart").and_then(|v| v.as_bool()).unwrap_or(false);
                        let profiles = row
                            .get("profiles")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let profile_styles = row
                            .get("profile_styles")
                            .and_then(|v| v.as_object())
                            .map(|obj| {
                                obj.iter()
                                    .filter_map(|(name, style)| {
                                        let style = style.as_object()?;
                                        let abbr = style
                                            .get("abbr")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let color = style
                                            .get("color")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        Some((name.clone(), (abbr, color)))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let active_profile = row
                            .get("active_profile")
                            .and_then(|v| v.as_str())
                            .unwrap_or("auto")
                            .to_string();
                        let in_active_profile = row
                            .get("in_active_profile")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let is_adapter = row
                            .get("is_adapter")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let profile_locked = row
                            .get("profile_locked")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(is_adapter);
                        let is_control = row
                            .get("is_control")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let live_only = row.get("live_only").and_then(|v| v.as_bool()).unwrap_or(false);
                        let version = row.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let git_commit = row.get("git_commit").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let setup_url = row.get("setup_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let authority = row.get("authority").and_then(|v| v.as_u64()).map(|x| x as u32).unwrap_or(2);
                        let price = row.get("price").and_then(|v| v.as_u64()).map(|x| x as u32).unwrap_or(0);
                        let min_rank = row.get("min_rank").and_then(|v| v.as_f64()).map(|x| x as f32).unwrap_or(0.0);
                        let color = row.get("color").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let derived_from = row
                            .get("derived_from")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let is_remote = row
                            .get("is_remote")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let last_seen_ms = row.get("last_seen").and_then(|v| v.as_i64());

                        stats.module_last_seen.insert(name.to_string(), last_seen_ms);
                        stats.module_entries.push(ModuleStatus {
                            name: name.to_string(),
                            description,
                            status,
                            position: position.to_string(),
                            credentials,
                            credential_values,
                            config_complete,
                            alive,
                            avg_ms,
                            ping_ms,
                            ram_bytes,
                            autostart,
                            profiles,
                            profile_styles,
                            active_profile,
                            in_active_profile,
                            is_adapter,
                            profile_locked,
                            is_control,
                            live_only,
                            building,
                            build_percent,
                            version,
                            git_commit,
                            setup_url,
                            authority,
                            price,
                            min_rank,
                            color,
                            derived_from,
                            is_remote,
                        });
                    }
                }
        }
    }
}

/// Queries polled every tick regardless of which windows are open: the engine's
/// `stats` aggregates (one virtual query replacing the six raw-SQL stats queries
/// Phase 2 removed) plus the module list and DB/pipeline status the header shows.
pub fn core_queries(chart_time: ChartTime, columns: u32) -> Vec<(&'static str, String)> {
    let stats_payload = serde_json::json!({
        "window_secs": chart_time.window_secs(),
        "columns": columns,
    })
    .to_string();
    vec![
        ("stats", stats_payload),
        ("module_list", "SELECT 1".to_string()), // virtual query, engine returns module list
        ("profile_list", "SELECT 1".to_string()), // virtual: profiles + active profile
        ("db_status", "SELECT 1".to_string()),   // virtual: timeline/userdb backup status + pipeline_paused
        ("stream_live", "SELECT 1".to_string()), // virtual: aggregate stream liveness + manual override
    ]
}

/// The `stats_chart` query for one metric/source/window selection. Sent only
/// while the chart window is in metrics mode, so its (heavier) aggregation does
/// not run for operators who never open the graph.
pub fn metrics_chart_query(
    metric: &str,
    source: &str,
    window_secs: u64,
    buckets: u32,
    refresh: u32,
) -> (&'static str, String) {
    let mut payload = serde_json::json!({
        "metric": metric,
        "window_secs": window_secs,
        "buckets": buckets,
    });
    if !source.is_empty() {
        payload["source"] = serde_json::json!(source);
    }
    if refresh > 0 {
        payload["refresh"] = serde_json::json!(refresh);
    }
    ("stats_chart", payload.to_string())
}

/// Queries polled ONLY while their owning window is open. Each maps to the
/// window(s) that render its result: `stream_leaderboard` → the top-users view,
/// `userdb_list_users` → user management AND the top-users view (which takes its
/// displayed score/total from the user-db, keeping only the order/earned from
/// the leaderboard), `stream_schedule` → the stream manager, `audit_list` → the
/// audit view. These are the heavier per-window reads; not firing them while
/// their window is closed is the whole point — it lets the poll load scale with
/// what is on screen instead of running unconditionally every tick.
///
/// `audit_limit` is the operator's configured row count (the TUI's
/// `audit_limit` setting); it is only baked into the `audit_list` payload when
/// that window is open.
pub fn extended_queries(
    show_top_users: bool,
    show_user_admin: bool,
    show_stream: bool,
    show_audit: bool,
    audit_limit: i32,
) -> Vec<(&'static str, String)> {
    let mut q = Vec::new();
    if show_top_users {
        q.push(("stream_leaderboard", "{}".to_string())); // virtual: current-stream ranking (cached report)
    }
    if show_top_users || show_user_admin {
        // Both windows read the user-db: management renders it directly and
        // top-users uses it for the authoritative score/total and tier colour.
        q.push(("userdb_list_users", r#"{"limit":500}"#.to_string())); // virtual: user DB list (score DESC)
    }
    if show_stream {
        q.push(("stream_schedule", "{}".to_string())); // virtual: desired stream control + adapter statuses
    }
    if show_audit {
        let limit = if audit_limit > 0 { audit_limit } else { DEFAULT_AUDIT_LIMIT };
        q.push((
            "audit_list",
            serde_json::json!({ "limit": limit, "offset": 0 }).to_string(),
        )); // virtual: held-for-audit messages (TUI-only)
    }
    q
}

/// A one-line, honest summary of a `pipeline_set_paused` response for the log
/// window. `held_messages` / `resumed_messages` are backlog SIZES — the release
/// after a resume is detached and keeps running in the background — so neither
/// is ever reported as work completed.
pub fn pipeline_pause_note(result: &DatabaseQueryResult) -> Option<String> {
    if !result.success {
        return Some(if result.error.is_empty() {
            "pipeline pause toggle failed (no error detail)".to_string()
        } else {
            format!("pipeline pause toggle failed: {}", result.error)
        });
    }
    let v: serde_json::Value = serde_json::from_slice(&result.result_blob).ok()?;
    let paused = v.get("paused").and_then(|b| b.as_bool()).unwrap_or(false);
    if v.get("changed").and_then(|b| b.as_bool()).unwrap_or(false) {
        if paused {
            let held = v.get("held_messages").and_then(|n| n.as_u64()).map(|x| x as u32).unwrap_or(0);
            Some(format!("pipeline PAUSED — holding {} queued message(s)", held))
        } else {
            let released = v.get("resumed_messages").and_then(|n| n.as_u64()).map(|x| x as u32).unwrap_or(0);
            Some(format!(
                "pipeline RESUMED — releasing {} held message(s) in the background",
                released
            ))
        }
    } else {
        // Idempotent re-toggle: the gate was already in the requested state.
        Some(if paused { "pipeline already paused" } else { "pipeline already running" }.to_string())
    }
}

/// Parse a user object from the engine's `{success, user, users, ...}` envelope.
fn parse_user(v: &serde_json::Value) -> Option<UserSummary> {
    let uuid7 = v.get("uuid7").and_then(|x| x.as_str())?.to_string();
    let channels = v
        .get("channels")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let platform = c.get("platform").and_then(|x| x.as_str()).unwrap_or("");
                    let channel_id = c.get("channel_id").and_then(|x| x.as_str()).unwrap_or("");
                    let handle = c.get("handle").and_then(|x| x.as_str()).unwrap_or("");
                    if platform.is_empty() && channel_id.is_empty() && handle.is_empty() {
                        None
                    } else {
                        Some(format!("{}:{} ({})", platform, channel_id, handle))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Some(UserSummary {
        uuid7,
        username: v.get("username").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        is_sponsor: v.get("is_sponsor").and_then(|x| x.as_bool()).unwrap_or(false),
        is_moderator: v.get("is_moderator").and_then(|x| x.as_bool()).unwrap_or(false),
        is_admin: v.get("is_admin").and_then(|x| x.as_bool()).unwrap_or(false),
        is_owner: v.get("is_owner").and_then(|x| x.as_bool()).unwrap_or(false),
        score: v.get("score").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
        merits: v.get("merits").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
        demerits: v.get("demerits").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
        channels,
        flags: v.get("flags").and_then(|x| x.as_str()).unwrap_or("{}").to_string(),
        total_score: v.get("total_score").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
        messages_sent: v.get("messages_sent").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
        rank: v.get("rank").and_then(|x| x.as_f64()).map(|f| f as f32).unwrap_or(0.0),
    })
}

/// Parse the engine's stream-schedule object (`stream_schedule` poll, or the
/// `stream_control` write's echo).
fn parse_stream_schedule(v: &serde_json::Value) -> StreamScheduleView {
    StreamScheduleView {
        title: v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        scheduled_start_ms: v.get("scheduled_start_ms").and_then(|x| x.as_i64()).unwrap_or(0),
        thumbnail_path: v.get("thumbnail_path").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        revision: v.get("revision").and_then(|x| x.as_u64()).unwrap_or(0),
        statuses: v
            .get("statuses")
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|s| StreamControlStatusView {
                        platform: s.get("platform").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        revision: s.get("revision").and_then(|x| x.as_u64()).unwrap_or(0),
                        ok: s.get("ok").and_then(|x| x.as_bool()).unwrap_or(false),
                        message: s.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Merge a fresh user object into the list + detail view. The list is then
/// stable-sorted by score DESC to match the engine's `userdb_list_users` order,
/// so an authoritative mutation does not leave the row out of place between
/// polls.
fn apply_user(stats: &mut GlobalStats, user: UserSummary) {
    if let Some(existing) = stats.users.iter_mut().find(|x| x.uuid7 == user.uuid7) {
        *existing = user.clone();
    }
    stats.user_detail_for = Some(user.uuid7.clone());
    stats.user_detail = Some(user);
    // Stable sort: equal scores keep their existing relative order.
    stats.users.sort_by_key(|b| std::cmp::Reverse(b.score));
}

/// Parse a `user_activity` object into an [`ActivitySeries`]. `None` when the
/// blob is not a recognizable object.
fn parse_activity_series(v: &serde_json::Value) -> Option<ActivitySeries> {
    let uuid7 = v.get("uuid7").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let series = v
        .get("series")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|b| ActivityBucket {
                    bucket: b.get("bucket").and_then(|x| x.as_i64()).unwrap_or(0),
                    messages: b.get("messages").and_then(|x| x.as_i64()).unwrap_or(0),
                    commands: b.get("commands").and_then(|x| x.as_i64()).unwrap_or(0),
                    score: b.get("score").and_then(|x| x.as_i64()).unwrap_or(0),
                    merits: b.get("merits").and_then(|x| x.as_i64()).unwrap_or(0),
                    demerits: b.get("demerits").and_then(|x| x.as_i64()).unwrap_or(0),
                    donations: b.get("donations").and_then(|x| x.as_i64()).unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    let bans = v
        .get("bans")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|b| ActivityBan {
                    banned_at: b.get("banned_at").and_then(|x| x.as_i64()).unwrap_or(0),
                    unbanned_at: b.get("unbanned_at").and_then(|x| x.as_i64()).unwrap_or(0),
                    reason: b.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    issuer_uuid7: b.get("issuer_uuid7").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let timeouts = v
        .get("timeouts")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|t| ActivityTimeout {
                    issued_at: t.get("issued_at").and_then(|x| x.as_i64()).unwrap_or(0),
                    duration_secs: t.get("duration_secs").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
                    reason: t.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    issuer_uuid7: t.get("issuer_uuid7").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(ActivitySeries {
        uuid7,
        window_start_ms: v.get("window_start_ms").and_then(|x| x.as_i64()).unwrap_or(0),
        window_end_ms: v.get("window_end_ms").and_then(|x| x.as_i64()).unwrap_or(0),
        bucket_ms: v.get("bucket_ms").and_then(|x| x.as_i64()).unwrap_or(0),
        series,
        bans,
        timeouts,
    })
}

/// Parse the `events` array of a `timeline_list` / `timeline_delete_audit`
/// response. A missing/non-array value yields an empty list.
fn parse_timeline_events(events: Option<&serde_json::Value>) -> Vec<TimelineEvent> {
    events
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|e| TimelineEvent {
                    timeline_id_uuid7: e.get("timeline_id_uuid7").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    event_type: e.get("event_type").and_then(|x| x.as_i64()).map(|x| x as i32).unwrap_or(0),
                    platform: e.get("platform").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    raw_message: e.get("raw_message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    command: e.get("command").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    flags: e.get("flags").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    user_uuid7: e.get("user_uuid7").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    processed_message: e.get("processed_message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    error_message: e.get("error_message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    persisted_at: e.get("persisted_at").and_then(|x| x.as_i64()).unwrap_or(0),
                    pipeline_status: e.get("pipeline_status").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parse the `counts` object of a `timeline_list` response.
fn parse_timeline_counts(counts: Option<&serde_json::Value>) -> TimelineCounts {
    let get = |k: &str| {
        counts
            .and_then(|c| c.get(k))
            .and_then(|x| x.as_u64())
            .map(|x| x as u32)
            .unwrap_or(0)
    };
    TimelineCounts {
        total: get("total"),
        chat: get("chat"),
        logs: get("logs"),
        errors: get("errors"),
        score: get("score"),
        audit: get("audit"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn userdb_result(query_id: &str, success: bool, error: &str, envelope: &serde_json::Value) -> DatabaseQueryResult {
        DatabaseQueryResult {
            query_id: query_id.to_string(),
            success,
            error: error.to_string(),
            result_blob: if success { envelope.to_string().into_bytes() } else { Vec::new() },
        }
    }

    #[test]
    fn parses_userdb_list_users_into_stats() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!({
            "success": true,
            "users": [
                {
                    "uuid7": "u1", "username": "alice",
                    "is_sponsor": true, "is_moderator": false, "is_admin": true, "is_owner": false,
                    "score": 60, "merits": 10, "demerits": 2,
                    "channels": [{"platform": "twitch", "channel_id": "c1", "handle": "alice"}],
                    "flags": "{}", "created_at": 1, "updated_at": 2, "rank": 0.93,
                },
                {
                    "uuid7": "u2", "username": "bob",
                    "is_sponsor": false, "is_moderator": false, "is_admin": false, "is_owner": false,
                    "score": -20, "merits": 0, "demerits": 5,
                    "channels": [], "flags": "{}", "created_at": 1, "updated_at": 2, "rank": 0.02,
                }
            ]
        });
        let result = userdb_result("userdb_list_users", true, "", &envelope);
        update_stats_from_query(&mut stats, "userdb_list_users", &result);

        assert_eq!(stats.users.len(), 2);
        assert_eq!(stats.users[0].username, "alice");
        assert_eq!(stats.users[0].score, 60);
        assert!(stats.users[0].is_sponsor);
        assert_eq!(stats.users[0].channels.len(), 1);
        // The tier NAME comes from the operator-editable, env-dependent rank
        // chart, so assert the parsed rank and that `rank_tier` goes THROUGH the
        // chart — not a fixed mineral name (which the live chart may not use).
        assert_eq!(stats.users[0].rank, 0.93);
        assert_eq!(stats.users[1].rank, 0.02);
        assert_eq!(
            stats.users[0].rank_tier(),
            crate::rank_chart::chart().name_for_rank(0.93)
        );
        assert_eq!(
            stats.users[1].rank_tier(),
            crate::rank_chart::chart().name_for_rank(0.02)
        );
        assert!(stats.user_last_error.is_none());
    }

    #[test]
    fn parses_stream_leaderboard_into_stats() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!({
            "entries": [
                {"uuid": "u1", "username": "alice", "earned": 45, "score": 60},
                {"uuid": "u2", "username": "bob", "earned": 20, "score": 25},
                {"uuid": "u3", "username": "carol", "earned": -8, "score": -8},
            ]
        });
        let result = userdb_result("stream_leaderboard", true, "", &envelope);
        update_stats_from_query(&mut stats, "stream_leaderboard", &result);

        assert_eq!(stats.leaderboard.len(), 3);
        assert_eq!(stats.leaderboard[0].username, "alice");
        assert_eq!(stats.leaderboard[0].earned, 45);
        assert_eq!(stats.leaderboard[0].score, 60);
        assert_eq!(stats.leaderboard[2].earned, -8);

        // An empty report (the module has not run yet) yields an empty list.
        let empty = userdb_result("stream_leaderboard", true, "", &serde_json::json!({"entries": []}));
        update_stats_from_query(&mut stats, "stream_leaderboard", &empty);
        assert!(stats.leaderboard.is_empty());
    }

    #[test]
    fn parses_userdb_get_user_and_values() {
        let mut stats = GlobalStats::default();
        let detail = userdb_result(
            "userdb_get_user",
            true,
            "",
            &serde_json::json!({
                "success": true,
                "user": {
                    "uuid7": "u1", "username": "alice",
                    "is_sponsor": false, "is_moderator": false, "is_admin": false, "is_owner": false,
                    "score": 12, "merits": 3, "demerits": 1,
                    "channels": [], "flags": "{}", "created_at": 1, "updated_at": 2,
                }
            }),
        );
        update_stats_from_query(&mut stats, "userdb_get_user", &detail);
        assert_eq!(stats.user_detail.as_ref().unwrap().username, "alice");
        assert_eq!(stats.user_detail_for.as_deref(), Some("u1"));
        let epoch = stats.user_detail_epoch;
        assert!(epoch > 0);

        let values = userdb_result(
            "userdb_list_user_values",
            true,
            "",
            &serde_json::json!({
                "success": true,
                "values": [
                    {"key": "notes", "value": "hello"},
                    {"key": "name_color", "value": "#ff00aa"},
                ]
            }),
        );
        update_stats_from_query(&mut stats, "userdb_list_user_values", &values);
        assert_eq!(stats.user_values.len(), 2);
        assert_eq!(stats.user_values[0].key, "notes");
        assert!(stats.user_values_epoch > 0);
    }

    #[test]
    fn surfaces_userdb_errors() {
        let mut stats = GlobalStats::default();
        let fail = userdb_result("userdb_get_user", false, "User not found", &serde_json::json!({}));
        update_stats_from_query(&mut stats, "userdb_get_user", &fail);
        assert_eq!(stats.user_last_error.as_deref(), Some("User not found"));
    }

    #[test]
    fn writes_upsert_values_locally() {
        let mut stats = GlobalStats::default();
        stats.user_values = vec![UserValue { key: "notes".into(), value: "old".into() }];
        let written = userdb_result(
            "userdb_write_user_value",
            true,
            "",
            &serde_json::json!({
                "success": true,
                "value": {"key": "notes", "value": "new"}
            }),
        );
        update_stats_from_query(&mut stats, "userdb_write_user_value", &written);
        assert_eq!(stats.user_values[0].value, "new");
    }

    fn user_row(uuid: &str, username: &str, score: i32, total_score: i32) -> UserSummary {
        UserSummary {
            uuid7: uuid.to_string(),
            username: username.to_string(),
            score,
            total_score,
            ..Default::default()
        }
    }

    #[test]
    fn a_score_adjustment_response_replaces_the_row_authoritatively() {
        let mut stats = GlobalStats {
            users: vec![
                user_row("u1", "alice", 60, 60),
                user_row("u2", "bob", 10, 10),
            ],
            ..Default::default()
        };
        let result = userdb_result(
            "userdb_adjust_score",
            true,
            "",
            &serde_json::json!({
                "success": true,
                "user": {
                    "uuid7": "u1", "username": "alice",
                    "score": 55, "total_score": 60,
                }
            }),
        );
        update_stats_from_query(&mut stats, "userdb_adjust_score", &result);

        let alice = stats.users.iter().find(|u| u.uuid7 == "u1").unwrap();
        assert_eq!(alice.score, 55, "the response's score must replace the row");
        assert_eq!(alice.total_score, 60, "total_score is carried too");
        assert!(stats.user_last_error.is_none());
        assert_eq!(stats.user_detail.as_ref().unwrap().score, 55);
    }

    #[test]
    fn a_failed_adjustment_keeps_the_rows_and_surfaces_the_error() {
        let mut stats = GlobalStats {
            users: vec![
                user_row("u1", "alice", 60, 60),
                user_row("u2", "bob", 10, 10),
            ],
            ..Default::default()
        };
        let result = userdb_result(
            "userdb_adjust_score",
            false,
            "score adjustment denied",
            &serde_json::json!({}),
        );
        update_stats_from_query(&mut stats, "userdb_adjust_score", &result);

        assert_eq!(stats.users.len(), 2, "a failure changes no row");
        assert_eq!(stats.users[0].score, 60);
        assert_eq!(stats.users[1].score, 10);
        assert_eq!(
            stats.user_last_error.as_deref(),
            Some("score adjustment denied")
        );
    }

    #[test]
    fn apply_user_re_sorts_the_list_by_score_desc() {
        let mut stats = GlobalStats {
            users: vec![
                user_row("u2", "bob", 10, 10),
                user_row("u1", "alice", 60, 60),
                user_row("u3", "carol", 30, 30),
            ],
            ..Default::default()
        };
        // An authoritative update raises bob above everyone.
        apply_user(&mut stats, user_row("u2", "bob", 90, 90));
        let order: Vec<&str> = stats.users.iter().map(|u| u.uuid7.as_str()).collect();
        assert_eq!(order, vec!["u2", "u1", "u3"]);

        // Equal scores keep their existing relative order (stable sort).
        let mut stats = GlobalStats {
            users: vec![
                user_row("u1", "alice", 60, 60),
                user_row("u2", "bob", 60, 60),
            ],
            ..Default::default()
        };
        apply_user(&mut stats, user_row("u2", "bob", 60, 60));
        let order: Vec<&str> = stats.users.iter().map(|u| u.uuid7.as_str()).collect();
        assert_eq!(order, vec!["u1", "u2"]);
    }

    #[test]
    fn each_extended_query_is_gated_on_its_own_window() {
        let has = |qs: &[(&'static str, String)], id: &str| qs.iter().any(|(i, _)| *i == id);

        // (show_top_users, show_user_admin, show_stream, show_audit, audit_limit)
        assert!(extended_queries(false, false, false, false, 100).is_empty());

        // Top-users window → the cached leaderboard AND the user-db list (the
        // authoritative source of the displayed score/total).
        let users = extended_queries(true, false, false, false, 100);
        assert!(has(&users, "stream_leaderboard"));
        assert!(
            has(&users, "userdb_list_users"),
            "top-users must poll the user-db for its score/total"
        );

        // User-management window → the user list, with the expected payload.
        let admin = extended_queries(false, true, false, false, 100);
        let userdb = admin
            .iter()
            .find(|(id, _)| *id == "userdb_list_users")
            .expect("user-management polls the user list");
        let payload: serde_json::Value = serde_json::from_str(&userdb.1).unwrap();
        assert_eq!(payload["limit"], 500);

        // Both windows open must not poll the user list twice.
        let both = extended_queries(true, true, false, false, 100);
        assert_eq!(
            both.iter().filter(|(id, _)| *id == "userdb_list_users").count(),
            1
        );

        // Stream-manager window → the schedule/control status.
        assert!(has(&extended_queries(false, false, true, false, 100), "stream_schedule"));

        // Audit window → the held messages, sized by the configured limit.
        let audit = extended_queries(false, false, false, true, 25);
        let audit_q = audit
            .iter()
            .find(|(id, _)| *id == "audit_list")
            .expect("audit window polls the held list");
        let audit_payload: serde_json::Value = serde_json::from_str(&audit_q.1).unwrap();
        assert_eq!(audit_payload["limit"], 25);
        assert_eq!(audit_payload["offset"], 0);
        // A non-positive configured limit falls back to the default.
        let fallback = extended_queries(false, false, false, true, 0);
        let fb = fallback.iter().find(|(id, _)| *id == "audit_list").unwrap();
        let fb_payload: serde_json::Value = serde_json::from_str(&fb.1).unwrap();
        assert_eq!(fb_payload["limit"], DEFAULT_AUDIT_LIMIT);

        // The always-on core set must never include a heavy per-window read.
        assert!(core_queries(ChartTime::default(), 240).iter().all(|(id, _)| ![
            "userdb_list_users",
            "stream_leaderboard",
            "stream_schedule",
            "audit_list"
        ]
        .contains(id)));
    }

    #[test]
    fn parses_audit_list_into_stats() {
        let mut stats = GlobalStats::default();
        // The engine answers `audit_list` with a plain array of held rows; the
        // flags column arrives under the key `reason`, and `persisted_at` may be
        // null.
        let envelope = serde_json::json!([
            {
                "uuid7": "a1", "platform": "twitch", "raw_message": "held one",
                "user_uuid7": "u1", "reason": "{\"kind\":\"review\"}", "persisted_at": 1700000000000i64
            },
            {
                "uuid7": "a2", "platform": "youtube", "raw_message": "held two",
                "user_uuid7": null, "reason": null, "persisted_at": null
            }
        ]);
        let result = userdb_result("audit_list", true, "", &envelope);
        update_stats_from_query(&mut stats, "audit_list", &result);

        assert_eq!(stats.audit_entries.len(), 2);
        assert_eq!(stats.audit_entries[0].uuid7, "a1");
        assert_eq!(stats.audit_entries[0].platform, "twitch");
        assert_eq!(stats.audit_entries[0].reason, "{\"kind\":\"review\"}");
        assert_eq!(stats.audit_entries[0].persisted_at, Some(1700000000000));
        // Nulls collapse to empty/None rather than failing the row.
        assert_eq!(stats.audit_entries[1].user_uuid7, "");
        assert_eq!(stats.audit_entries[1].reason, "");
        assert_eq!(stats.audit_entries[1].persisted_at, None);
        assert_eq!(stats.audit_epoch, 1, "an audit reply bumps the loaded epoch");

        // An empty list (nothing held) still counts as a loaded reply.
        let empty = userdb_result("audit_list", true, "", &serde_json::json!([]));
        update_stats_from_query(&mut stats, "audit_list", &empty);
        assert!(stats.audit_entries.is_empty());
        assert_eq!(stats.audit_epoch, 2);
        // A failed list leaves the last-known rows and epoch untouched.
        let failed = userdb_result("audit_list", false, "audit_list failed", &serde_json::json!([]));
        update_stats_from_query(&mut stats, "audit_list", &failed);
        assert_eq!(stats.audit_epoch, 2);
    }

    #[test]
    fn module_list_carries_the_aggregate_module_load_state() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {
                "name": "twitch",
                "connected_at": 1,
                "modules_configured": 3,
                "modules_live": 1,
                "modules_ready": false
            },
            {
                "name": "clip",
                "connected_at": null,
                "modules_configured": 3,
                "modules_live": 1,
                "modules_ready": false
            }
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.modules_configured, 3);
        assert_eq!(stats.modules_live, 1);
        assert!(!stats.modules_ready);

        // Every expected module is live now: the next poll must clear the
        // loading state, not latch it.
        let envelope = serde_json::json!([{
            "name": "twitch",
            "modules_configured": 3,
            "modules_live": 3,
            "modules_ready": true
        }]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.modules_live, 3);
        assert!(stats.modules_ready);
    }

    #[test]
    fn module_list_parses_profile_membership() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([{
            "name": "clip",
            "profiles": ["not_live", "gaming"],
            "profile_styles": {
                "not_live": {"abbr": "off", "color": "#64748b"},
                "gaming": {"abbr": "GME", "color": "#22c55e"}
            },
            "active_profile": "gaming",
            "in_active_profile": true
        }]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.module_entries.len(), 1);
        assert_eq!(
            stats.module_entries[0].profiles,
            vec!["not_live".to_string(), "gaming".to_string()]
        );
        assert_eq!(
            stats.module_entries[0].profile_styles.get("gaming"),
            Some(&("GME".to_string(), "#22c55e".to_string()))
        );
        assert_eq!(
            stats.module_entries[0].profile_styles.get("not_live"),
            Some(&("off".to_string(), "#64748b".to_string()))
        );
        assert_eq!(stats.module_entries[0].active_profile, "gaming");
        assert!(stats.module_entries[0].in_active_profile);
    }

    #[test]
    fn module_list_parses_derived_from_as_optional() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "fish", "position": "preprocess", "derived_from": null},
            {"name": "sr4-fish", "position": "preprocess", "derived_from": "fish"},
            {"name": "plain", "position": "preprocess"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.module_entries.len(), 3);
        assert_eq!(stats.module_entries[0].derived_from, None);
        assert_eq!(stats.module_entries[1].derived_from.as_deref(), Some("fish"));
        assert_eq!(stats.module_entries[2].derived_from, None);
    }

    #[test]
    fn profile_list_parses_the_profiles_and_effective_active() {
        let mut stats = GlobalStats::default();
        let blob = serde_json::json!({
            "active": "gaming",
            "effective_active": "currently_live",
            "profiles": [
                {"name": "not_live", "reserved": true, "abbr": "off", "color": "#64748b", "modules": ["a"]},
                {"name": "currently_live", "reserved": true, "abbr": "live", "color": "#22c55e", "modules": ["a", "b"]},
                {"name": "gaming", "reserved": false, "abbr": "GME", "color": "#8b5cf6", "modules": ["b"]}
            ]
        });
        update_stats_from_query(
            &mut stats,
            "profile_list",
            &userdb_result("profile_list", true, "", &blob),
        );
        assert_eq!(stats.active_profile, "currently_live");
        assert_eq!(stats.profiles.len(), 3);
        assert_eq!(stats.profiles[0].name, "not_live");
        assert!(stats.profiles[0].reserved);
        assert_eq!(stats.profiles[0].abbr, "off");
        assert_eq!(stats.profiles[0].color, "#64748b");
        assert_eq!(stats.profiles[2].name, "gaming");
        assert!(!stats.profiles[2].reserved);
        assert_eq!(stats.profiles[2].abbr, "GME");
        assert_eq!(stats.profiles[2].color, "#8b5cf6");
        assert_eq!(stats.profiles[2].modules, vec!["b".to_string()]);
    }

    #[test]
    fn an_empty_module_list_is_ready_and_clears_a_stale_loading_state() {
        let mut stats = GlobalStats {
            modules_configured: 4,
            modules_live: 1,
            modules_ready: false,
            ..Default::default()
        };
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &serde_json::json!([])),
        );
        assert_eq!(stats.modules_configured, 0);
        assert_eq!(stats.modules_live, 0);
        assert!(stats.modules_ready);
    }

    #[test]
    fn engine_info_fills_the_engine_version_and_commit() {
        let mut stats = GlobalStats::default();
        let result = DatabaseQueryResult {
            query_id: "engine_info".to_string(),
            success: true,
            error: String::new(),
            result_blob: br#"{"port":9734,"pin":42,"version":"0.1.0","git_commit":"abc1234"}"#.to_vec(),
        };
        update_stats_from_query(&mut stats, "engine_info", &result);
        assert_eq!(stats.engine_version, "0.1.0");
        assert_eq!(stats.engine_git_commit, "abc1234");

        // An absent key leaves the previous value alone? No: the response is a
        // complete snapshot, so a missing field means "not reported" and must
        // not resurrect a stale version from an older connection.
        let partial = DatabaseQueryResult {
            query_id: "engine_info".to_string(),
            success: true,
            error: String::new(),
            result_blob: br#"{"port":9734}"#.to_vec(),
        };
        update_stats_from_query(&mut stats, "engine_info", &partial);
        assert!(stats.engine_version.is_empty());
        assert!(stats.engine_git_commit.is_empty());

        // A failed read changes nothing; the logo keeps the last good identity
        // until a successful response or `forget_engine` clears it.
        let mut stats = GlobalStats {
            engine_version: "0.1.0".into(),
            engine_git_commit: "abc1234".into(),
            ..Default::default()
        };
        let failed = DatabaseQueryResult {
            query_id: "engine_info".to_string(),
            success: false,
            error: "boom".into(),
            result_blob: Vec::new(),
        };
        update_stats_from_query(&mut stats, "engine_info", &failed);
        assert_eq!(stats.engine_version, "0.1.0");
        assert_eq!(stats.engine_git_commit, "abc1234");
    }

    #[test]
    fn engine_info_parses_authority_tiers_and_falls_back_for_old_engines() {
        let result = |blob: &str| DatabaseQueryResult {
            query_id: "engine_info".to_string(),
            success: true,
            error: String::new(),
            result_blob: blob.as_bytes().to_vec(),
        };
        let mut stats = GlobalStats::default();
        update_stats_from_query(
            &mut stats,
            "engine_info",
            &result(r#"{"authority_tiers":[{"name":"guest","value":0},{"name":"boss","value":9}]}"#),
        );
        assert_eq!(
            stats.authority_tiers,
            vec![
                AuthorityTier { name: "guest".into(), value: 0 },
                AuthorityTier { name: "boss".into(), value: 9 },
            ]
        );

        // An old engine omits the key: restore the built-in list rather than
        // leaving the custom one from a previous connection.
        update_stats_from_query(&mut stats, "engine_info", &result(r#"{"version":"0.0.1"}"#));
        assert_eq!(stats.authority_tiers, default_authority_tiers());
        assert_eq!(
            stats.authority_tiers.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["user", "sponsor", "mod", "admin", "owner"]
        );
    }

    fn db_status_result(blob: &str) -> DatabaseQueryResult {
        DatabaseQueryResult {
            query_id: "db_status".to_string(),
            success: true,
            error: String::new(),
            result_blob: blob.as_bytes().to_vec(),
        }
    }

    #[test]
    fn modules_ever_ready_latches_after_the_first_full_load() {
        let mut stats = GlobalStats::default();
        assert!(!stats.modules_ever_ready);
        let ready = DatabaseQueryResult {
            query_id: "module_list".to_string(),
            success: true,
            error: String::new(),
            result_blob: serde_json::to_vec(&serde_json::json!([{
                "name": "m", "modules_configured": 2, "modules_live": 2, "modules_ready": true
            }])).unwrap(),
        };
        update_stats_from_query(&mut stats, "module_list", &ready);
        assert!(stats.modules_ever_ready);
        // A manual stop later flips modules_ready false but must not un-latch.
        let stopped = DatabaseQueryResult {
            query_id: "module_list".to_string(),
            success: true,
            error: String::new(),
            result_blob: serde_json::to_vec(&serde_json::json!([{
                "name": "m", "modules_configured": 2, "modules_live": 1, "modules_ready": false
            }])).unwrap(),
        };
        update_stats_from_query(&mut stats, "module_list", &stopped);
        assert!(!stats.modules_ready);
        assert!(stats.modules_ever_ready);
    }

    #[test]
    fn db_status_carries_the_pipeline_pause_gate() {
        let mut stats = GlobalStats::default();
        // Defaults to PAUSED, because that is the engine's own boot default.
        // The failure this guards against is the operator pressing `p` to start
        // the system during the first 2s poll window, having been shown no
        // badge, and having the press derived from a false "running" belief.
        assert!(
            stats.pipeline_paused,
            "the UI must start believing what the engine does at boot, so the \
             first `p` press is derived from the truth"
        );

        update_stats_from_query(&mut stats, "db_status", &db_status_result(r#"{"pipeline_paused":true}"#));
        assert!(stats.pipeline_paused, "paused=true must land");

        // The 2s poll is the authority, so a running engine must clear a stale
        // local pause (and vice versa) rather than only ever setting it.
        update_stats_from_query(&mut stats, "db_status", &db_status_result(r#"{"pipeline_paused":false}"#));
        assert!(!stats.pipeline_paused, "paused=false must clear a local pause");

        // Alongside the other db_status flags, not instead of them.
        update_stats_from_query(
            &mut stats,
            "db_status",
            &db_status_result(r#"{"timeline_backup":true,"userdb_backup":false,"pipeline_paused":true}"#),
        );
        assert!(stats.timeline_backup && !stats.userdb_backup && stats.pipeline_paused);
    }

    #[test]
    fn db_status_carries_the_timeline_db_size_and_target() {
        let mut stats = GlobalStats::default();
        // 64 MiB and a 50 MB target.
        update_stats_from_query(
            &mut stats,
            "db_status",
            &db_status_result(
                r#"{"pipeline_paused":false,"timeline_db_size_bytes":67108864,"timeline_db_target_mb":50}"#,
            ),
        );
        assert!(
            (stats.db_size_mb - 64.0).abs() < 0.01,
            "size bytes must be converted to MiB: {}",
            stats.db_size_mb
        );
        assert_eq!(stats.db_target_mb, 50, "target must be adopted");

        // An absent field keeps the last value (the engine always sends them).
        update_stats_from_query(&mut stats, "db_status", &db_status_result(r#"{"pipeline_paused":false}"#));
        assert!((stats.db_size_mb - 64.0).abs() < 0.01, "absent size keeps the last value");
        assert_eq!(stats.db_target_mb, 50);
    }

    #[test]
    fn db_status_carries_the_blocked_dependency_and_recovery_intent() {
        let mut stats = GlobalStats::default();
        assert!(stats.blocked_reason.is_none(), "starts unblocked");

        // A blocked reason and the resume intent land.
        update_stats_from_query(
            &mut stats,
            "db_status",
            &db_status_result(r#"{"pipeline_paused":true,"blocked_reason":"user_db","resume_when_unblocked":true}"#),
        );
        assert_eq!(stats.blocked_reason.as_deref(), Some("user_db"));
        assert!(stats.resume_when_unblocked);

        // An absent/null reason CLEARS a stale block (the dependency came back),
        // unlike the pause flag which holds its last value.
        update_stats_from_query(
            &mut stats,
            "db_status",
            &db_status_result(r#"{"pipeline_paused":false,"blocked_reason":null,"resume_when_unblocked":false}"#),
        );
        assert!(stats.blocked_reason.is_none(), "null must clear the block");
        assert!(!stats.resume_when_unblocked);

        // A resume requested while blocked answers with the block still set and
        // the intent recorded, so the UI must adopt BOTH from the toggle reply.
        let reply = DatabaseQueryResult {
            query_id: "pipeline_set_paused".to_string(),
            success: true,
            error: String::new(),
            result_blob: br#"{"paused":true,"changed":false,"blocked_reason":"timeline_db","resume_when_unblocked":true}"#.to_vec(),
        };
        update_stats_from_query(&mut stats, "pipeline_set_paused", &reply);
        assert_eq!(stats.blocked_reason.as_deref(), Some("timeline_db"));
        assert!(stats.resume_when_unblocked);
    }

    #[test]
    fn db_status_without_the_field_keeps_the_last_known_pause_state() {
        let mut stats = GlobalStats { pipeline_paused: true, ..Default::default() };
        // An older engine (or a partial blob) has no such key. Holding the last
        // known state is the safe direction: the alternative is clearing the
        // badge and deriving the operator's first `p` press from "running",
        // which sends a no-op against an engine that is actually paused.
        update_stats_from_query(&mut stats, "db_status", &db_status_result(r#"{"timeline_backup":true}"#));
        assert!(stats.pipeline_paused, "a keyless blob must not clear a known pause");
        // A non-bool of the right name is unusable, so it also holds.
        update_stats_from_query(&mut stats, "db_status", &db_status_result(r#"{"pipeline_paused":"yes"}"#));
        assert!(stats.pipeline_paused, "a malformed field must not clear a known pause");
        // An explicit false is real data, and must win over the held value.
        update_stats_from_query(&mut stats, "db_status", &db_status_result(r#"{"pipeline_paused":false}"#));
        assert!(!stats.pipeline_paused, "an explicit false is authoritative and must clear it");
    }

    #[test]
    fn a_malformed_db_status_blob_does_not_panic() {
        let mut stats = GlobalStats { pipeline_paused: true, ..Default::default() };
        // Unparseable blob: the whole read is skipped, so the last known state
        // stands (the next 2s poll carries the real one).
        for blob in ["", "not json", r#"{"pipeline_paused":"#] {
            update_stats_from_query(&mut stats, "db_status", &db_status_result(blob));
            assert!(stats.pipeline_paused, "unparseable db_status ({:?}) must not clear the state", blob);
        }
        // Parseable but carrying no usable flag: same reasoning, hold the state.
        // (Note this differs from the two backup flags beside it, which default
        // to false — a false reading there only withholds a warning, whereas a
        // false here hides the badge that the operator needs.)
        for blob in ["[]", "null", r#"{"pipeline_paused":"yes"}"#] {
            update_stats_from_query(&mut stats, "db_status", &db_status_result(blob));
            assert!(stats.pipeline_paused, "db_status ({:?}) with no usable flag must hold the state", blob);
        }
        // A failed db_status is skipped entirely, same as before.
        let mut failed = db_status_result(r#"{"pipeline_paused":true}"#);
        failed.success = false;
        update_stats_from_query(&mut stats, "db_status", &failed);
        assert!(stats.pipeline_paused);
    }

    fn pause_result(blob: &str, success: bool, error: &str) -> DatabaseQueryResult {
        DatabaseQueryResult {
            query_id: "pipeline_set_paused".to_string(),
            success,
            error: error.to_string(),
            result_blob: if success { blob.as_bytes().to_vec() } else { Vec::new() },
        }
    }

    #[test]
    fn the_pause_toggle_response_sets_the_state_the_engine_reports() {
        let mut stats = GlobalStats::default();
        update_stats_from_query(
            &mut stats,
            "pipeline_set_paused",
            &pause_result(r#"{"paused":true,"changed":true,"held_messages":3}"#, true, ""),
        );
        assert!(stats.pipeline_paused);

        update_stats_from_query(
            &mut stats,
            "pipeline_set_paused",
            &pause_result(r#"{"paused":false,"changed":true,"resumed_messages":3,"errors":[]}"#, true, ""),
        );
        assert!(!stats.pipeline_paused, "the resume response must clear the pause immediately");

        // Idempotent re-toggle: the engine answers with the state it is in, so
        // adopting the response is what keeps a double press from lying.
        update_stats_from_query(
            &mut stats,
            "pipeline_set_paused",
            &pause_result(r#"{"paused":false,"changed":false,"resumed_messages":0,"errors":[]}"#, true, ""),
        );
        assert!(!stats.pipeline_paused);
    }

    #[test]
    fn a_denied_pause_toggle_leaves_the_state_to_the_poll() {
        let mut stats = GlobalStats { pipeline_paused: true, ..Default::default() };
        update_stats_from_query(
            &mut stats,
            "pipeline_set_paused",
            &pause_result("", false, "pipeline_set_paused denied: not the TUI"),
        );
        assert!(stats.pipeline_paused, "a denial is not evidence the gate moved");
    }

    #[test]
    fn pause_notes_report_backlog_sizes_not_completed_work() {
        let note = |r: &DatabaseQueryResult| pipeline_pause_note(r).unwrap();

        assert!(note(&pause_result(r#"{"paused":true,"changed":true,"held_messages":42}"#, true, ""))
            .contains("42"));
        assert_eq!(
            note(&pause_result(r#"{"paused":true,"changed":true,"held_messages":42}"#, true, "")),
            "pipeline PAUSED — holding 42 queued message(s)"
        );
        // The release is detached: the number is what is being released, so the
        // wording must never read as "processed".
        let resumed = note(&pause_result(
            r#"{"paused":false,"changed":true,"resumed_messages":7,"errors":["x"]}"#,
            true,
            "",
        ));
        assert!(resumed.contains('7') && resumed.contains("releasing"), "{:?}", resumed);
        for banned in ["processed", "completed", "done"] {
            assert!(!resumed.to_lowercase().contains(banned), "{:?} must not claim work was {}", resumed, banned);
        }
        assert_eq!(
            note(&pause_result(r#"{"paused":true,"changed":false,"held_messages":0}"#, true, "")),
            "pipeline already paused"
        );
        assert_eq!(
            note(&pause_result(r#"{"paused":false,"changed":false,"resumed_messages":0}"#, true, "")),
            "pipeline already running"
        );
        assert_eq!(
            note(&pause_result("", false, "pipeline_set_paused denied: not the TUI")),
            "pipeline pause toggle failed: pipeline_set_paused denied: not the TUI"
        );
        // A success we cannot read is reported as nothing rather than guessed.
        assert!(pipeline_pause_note(&pause_result("garbage", true, "")).is_none());
    }

    /// Removing the engine from the TUI has to leave NOTHING of it on screen:
    /// not its connection details, not a status string that reads like a live
    /// link, not the pause state of a gate that no longer exists, and none of
    /// the numbers it was the only source of.
    #[test]
    fn forgetting_the_engine_clears_exactly_what_it_had_told_us() {
        let mut stats = GlobalStats {
            total_messages: 42,
            total_users: 7,
            total_commands: 9,
            platform_counts: [("twitch".to_string(), 5u32)].into_iter().collect(),
            platform_errors: [("twitch".to_string(), 2u32)].into_iter().collect(),
            db_size_mb: 12.5,
            db_target_mb: 99,
            engine_status: "connected".to_string(),
            engine_version: "0.1.0".to_string(),
            engine_git_commit: "abc1234".to_string(),
            module_entries: vec![ModuleStatus {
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
            }],
            connection: ConnectionInfo { ip: "10.0.0.1".into(), port: 9734, pin: 123456 },
            pipeline_paused: false,
            chart_time: ChartTime::Secs(4 * 3600),
            chart_start_ms: 1000,
            chart_end_ms: 2000,
            chart_bucket_ms: 100,
            pause_flash_tick: 77,
            ..Default::default()
        };
        assert!(!stats.engine_removed);

        stats.forget_engine();

        // The removal is itself the new state — the one fact that must survive.
        assert!(stats.engine_removed);
        // Connection info: an engine the TUI forgot has no address to show.
        assert_eq!(stats.connection.ip, "");
        assert_eq!(stats.connection.port, 0);
        assert_eq!(stats.connection.pin, 0);
        // Not a live-looking status, and the gate is back to the safe default
        // rather than frozen at whatever the last poll said.
        assert_ne!(stats.engine_status, "connected");
        // The build identity belongs to that engine too.
        assert!(stats.engine_version.is_empty());
        assert!(stats.engine_git_commit.is_empty());
        assert!(stats.pipeline_paused, "a forgotten engine leaves no belief about the gate");
        // Every engine-reported statistic.
        assert!(stats.module_entries.is_empty());
        assert!(stats.platform_counts.is_empty());
        assert!(stats.platform_errors.is_empty());
        assert_eq!(stats.db_size_mb, 0.0);
        assert_eq!(stats.total_messages, 0);
        assert_eq!(stats.total_users, 0);
        assert_eq!(stats.total_commands, 0);
        assert!(stats.chart_data.is_empty());
        assert!(!stats.timeline_backup && !stats.userdb_backup);
        // The user-database cache only ever arrives through the engine, so it
        // goes with it rather than sitting in the users window as a stale list.
        assert!(stats.users.is_empty());
        assert!(stats.user_detail.is_none());
        assert!(stats.user_values.is_empty());
        // ...but the draw loop's own clock is NOT the engine's to reset: that
        // would rewind the PAUSED blink's phase.
        assert_eq!(stats.pause_flash_tick, 77);
        // The operator's chosen window is not the engine's to forget...
        assert_eq!(stats.chart_time, ChartTime::Secs(4 * 3600));
        // ...but the engine's domain and buckets are.
        assert_eq!(stats.chart_start_ms, 0);
        assert_eq!(stats.chart_end_ms, 0);
        assert_eq!(stats.chart_bucket_ms, 0);
        // A default-built struct must not claim to have been removed.
        assert!(!GlobalStats::default().engine_removed);
    }

    #[test]
    fn parse_chart_time_accepts_every_alias_family() {
        let secs = |s| Some(ChartTime::Secs(s));
        // Seconds.
        for alias in ["s", "sec", "secs", "second", "seconds", "S", "SECONDS"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15), "{alias}");
        }
        // Minutes.
        for alias in ["m", "mi", "min", "mins", "minute", "minutes", "MIN"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15 * 60), "{alias}");
        }
        // Hours.
        for alias in ["h", "hr", "hrs", "hour", "hours", "HOURS"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15 * 3600), "{alias}");
        }
        // Days.
        for alias in ["d", "day", "days", "DAYS"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15 * 86_400), "{alias}");
        }
        // Weeks.
        for alias in ["w", "wk", "wks", "week", "weeks"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15 * 604_800), "{alias}");
        }
        // Months are 30 days.
        for alias in ["mo", "mon", "mons", "month", "months"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15 * 2_592_000), "{alias}");
        }
        // Years are 365 days.
        for alias in ["y", "yr", "yrs", "year", "years"] {
            assert_eq!(parse_chart_time(&format!("15{alias}")), secs(15 * 31_536_000), "{alias}");
        }
        // A bare integer means HOURS.
        assert_eq!(parse_chart_time("2"), secs(2 * 3600));
        assert_eq!(parse_chart_time(" 2 "), secs(2 * 3600));
        // Interior spaces and mixed case are ignored.
        assert_eq!(parse_chart_time("  2 Hr "), secs(2 * 3600));
        // All-time spellings.
        for alias in ["all", "alltime", "all-time", "ALL", "All-Time", " all time "] {
            assert_eq!(parse_chart_time(alias), Some(ChartTime::All), "{alias}");
        }
    }

    #[test]
    fn parse_chart_time_rejects_invalid_input() {
        for bad in ["", "   ", "h", "x5", "5x", "5.5h", "-5h", "5h30m", "all timez", "5,5", "0", "0h", "0s"] {
            assert_eq!(parse_chart_time(bad), None, "{bad:?} must be invalid");
        }
    }

    #[test]
    fn chart_time_labels_and_cycling() {
        assert_eq!(ChartTime::default(), ChartTime::Secs(16 * 3600));
        assert_eq!(ChartTime::default().label(), "16h");
        assert_eq!(ChartTime::All.label(), "all-time");
        assert_eq!(ChartTime::All.short_label(), "all");
        assert_eq!(ChartTime::Secs(3600).label(), "1h");
        assert_eq!(ChartTime::Secs(6 * 3600).label(), "6h");
        assert_eq!(ChartTime::Secs(90).label(), "90s");

        // The preset ladder in order.
        let labels: Vec<String> = CHART_PRESETS.iter().map(|p| p.label()).collect();
        assert_eq!(
            labels,
            vec!["5m", "30m", "1h", "4h", "8h", "16h", "24h", "1w", "2w", "1mo", "3mo", "1y", "all-time"]
        );

        // Cycling a preset walks the ladder and wraps.
        assert_eq!(ChartTime::Secs(300).prev(), ChartTime::All);
        assert_eq!(ChartTime::Secs(300).next(), ChartTime::Secs(1800));
        assert_eq!(ChartTime::All.next(), ChartTime::Secs(300));
        assert_eq!(ChartTime::All.prev(), ChartTime::Secs(31_536_000));

        // A custom duration snaps to the nearest preset in each direction.
        assert_eq!(ChartTime::Secs(2 * 3600).next(), ChartTime::Secs(4 * 3600));
        assert_eq!(ChartTime::Secs(2 * 3600).prev(), ChartTime::Secs(3600));
        assert_eq!(ChartTime::Secs(100).prev(), ChartTime::All);
        assert_eq!(ChartTime::Secs(99 * 365 * 24 * 3600).next(), ChartTime::All);
        // Custom values are deterministic across repeated calls.
        let custom = ChartTime::Secs(2 * 3600);
        assert_eq!(custom.next(), custom.next());
        assert_eq!(custom.prev(), custom.prev());
    }

    #[test]
    fn stats_parses_the_chart_domain_without_touching_the_selected_window() {
        let mut stats = GlobalStats {
            chart_time: ChartTime::Secs(4 * 3600),
            ..Default::default()
        };
        let result = DatabaseQueryResult {
            query_id: "stats".to_string(),
            success: true,
            error: String::new(),
            result_blob: br#"{
                "total_messages": 10,
                "chart_start_ms": 1000,
                "chart_end_ms": 5000,
                "chart_bucket_ms": 500,
                "chart_data": [
                    {"bucket": 1000, "platform": "twitch", "n": 3},
                    {"bucket": 3000, "platform": "youtube", "n": 7}
                ]
            }"#
            .to_vec(),
        };
        update_stats_from_query(&mut stats, "stats", &result);
        assert_eq!(stats.chart_start_ms, 1000);
        assert_eq!(stats.chart_end_ms, 5000);
        assert_eq!(stats.chart_bucket_ms, 500);
        assert_eq!(stats.chart_data.len(), 2);
        assert_eq!(stats.chart_time, ChartTime::Secs(4 * 3600), "stats must not overwrite the window");
    }

    #[test]
    fn core_queries_sends_the_selected_window_and_column_count() {
        let secs = core_queries(ChartTime::Secs(8 * 3600), 123);
        let payload: serde_json::Value = serde_json::from_str(&secs[0].1).unwrap();
        assert_eq!(secs[0].0, "stats");
        assert_eq!(payload["window_secs"], serde_json::json!(8 * 3600));
        assert_eq!(payload["columns"], serde_json::json!(123));

        let all = core_queries(ChartTime::All, 240);
        let payload: serde_json::Value = serde_json::from_str(&all[0].1).unwrap();
        assert_eq!(payload["window_secs"], serde_json::json!(0));
        assert_eq!(payload["columns"], serde_json::json!(240));
    }

    #[test]
    fn module_list_reads_the_self_reported_ram() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "twitch-adapter", "ram_bytes": 536870912u64},
            {"name": "remote-adapter", "ram_bytes": null},
            {"name": "legacy-adapter"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.module_entries[0].ram_bytes, Some(536_870_912));
        assert_eq!(stats.module_entries[1].ram_bytes, None);
        assert_eq!(stats.module_entries[2].ram_bytes, None);
    }

    #[test]
    fn module_list_reads_the_reported_ping_ms() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "local", "ping_ms": 42},
            {"name": "remote", "ping_ms": 1234u64},
            {"name": "zero", "ping_ms": 0},
            {"name": "null-ping", "ping_ms": null},
            {"name": "legacy"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.module_entries[0].ping_ms, Some(42));
        assert_eq!(stats.module_entries[1].ping_ms, Some(1234));
        assert_eq!(stats.module_entries[2].ping_ms, None, "zero means unknown");
        assert_eq!(stats.module_entries[3].ping_ms, None);
        assert_eq!(stats.module_entries[4].ping_ms, None, "missing field is unknown");
    }

    #[test]
    fn module_list_reads_the_setup_url() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "twitch-adapter", "setup_url": "https://dev.twitch.tv/console/apps"},
            {"name": "plain-adapter"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(
            stats.module_entries[0].setup_url,
            "https://dev.twitch.tv/console/apps"
        );
        assert_eq!(stats.module_entries[1].setup_url, "", "absent URL is empty");
    }

    #[test]
    fn module_list_reads_the_last_seen_time() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "twitch-adapter", "last_seen": 1_700_000_000_000i64},
            {"name": "remote-adapter", "last_seen": null},
            {"name": "legacy-adapter"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.last_seen_for("twitch-adapter"), Some(1_700_000_000_000));
        assert_eq!(stats.last_seen_for("remote-adapter"), None);
        assert_eq!(stats.last_seen_for("legacy-adapter"), None);
    }

    #[test]
    fn an_engine_tick_advances_the_clock_and_updates_each_module() {
        let mut stats = GlobalStats::default();
        stats.module_last_seen.insert("twitch".into(), Some(1_000));
        stats.module_last_seen.insert("clip".into(), Some(900));
        let tick = EngineTick {
            now_ms: 10_000,
            modules: vec![
                ModuleLastSeen { module_name: "twitch".into(), last_seen_ms: 9_500 },
                ModuleLastSeen { module_name: "clip".into(), last_seen_ms: 8_000 },
            ],
        };
        stats.apply_engine_tick(tick.now_ms, &tick.modules);
        assert_eq!(stats.last_tick_ms, Some(10_000));
        assert_eq!(stats.last_seen_for("twitch"), Some(9_500));
        assert_eq!(stats.last_seen_for("clip"), Some(8_000));
    }

    #[test]
    fn module_list_reads_build_percent() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "tts", "building": true, "build_percent": 34},
            {"name": "clamped", "building": true, "build_percent": 250},
            {"name": "old-engine", "building": true},
            {"name": "not-building"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.module_entries[0].building, true);
        assert_eq!(stats.module_entries[0].build_percent, Some(34));
        assert_eq!(stats.module_entries[1].build_percent, Some(100));
        assert_eq!(stats.module_entries[2].build_percent, None);
        assert_eq!(stats.module_entries[3].build_percent, None);
        assert_eq!(stats.module_entries[3].status, "offline");
    }

    #[test]
    fn module_list_reads_the_module_colour() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "twitch-adapter", "color": "#ff00aa"},
            {"name": "youtube-adapter"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert_eq!(stats.module_entries[0].color, "#ff00aa");
        assert_eq!(stats.module_entries[1].color, "", "absent colour is empty");
    }

    #[test]
    fn module_list_reads_is_remote_defaulting_false() {
        let mut stats = GlobalStats::default();
        let envelope = serde_json::json!([
            {"name": "twitch", "is_remote": false},
            {"name": "rig-twitch", "is_remote": true},
            {"name": "old-engine"}
        ]);
        update_stats_from_query(
            &mut stats,
            "module_list",
            &userdb_result("module_list", true, "", &envelope),
        );
        assert!(!stats.module_entries[0].is_remote);
        assert!(stats.module_entries[1].is_remote);
        assert!(!stats.module_entries[2].is_remote, "absent is_remote defaults false");
    }

    #[test]
    fn stats_metrics_parses_names_sources_and_totals() {
        let mut stats = GlobalStats::default();
        let payload = serde_json::json!([
            {"metric": "cpu", "sources": ["engine", "web-chat"], "samples": 42,
             "latest": 12.5, "latest_ms": 1_700_000_000_000_i64},
            {"metric": "ram", "sources": ["engine"], "samples": 7}
        ]);
        update_stats_from_query(
            &mut stats,
            "stats_metrics",
            &userdb_result("stats_metrics", true, "", &payload),
        );
        assert_eq!(stats.metrics.len(), 2);
        assert_eq!(stats.metrics[0].metric, "cpu");
        assert_eq!(stats.metrics[0].sources, vec!["engine", "web-chat"]);
        assert_eq!(stats.metrics[0].samples, 42);
        assert_eq!(stats.metrics[0].latest, 12.5);
        assert_eq!(stats.metrics[0].latest_ms, 1_700_000_000_000);
        assert_eq!(stats.metrics[1].metric, "ram");
        assert_eq!(stats.metrics[1].latest, 0.0, "absent latest defaults to 0");
    }

    #[test]
    fn stats_chart_parses_the_series() {
        let mut stats = GlobalStats::default();
        let payload = serde_json::json!({
            "metric": "cpu",
            "source": "engine",
            "window_secs": 3600,
            "buckets": 60,
            "bucket_ms": 60_000,
            "start_ms": 1_000,
            "series": [
                {"bucket": 0, "t_ms": 1_000, "avg": 1.5, "max": 2.0, "min": 1.0, "n": 3},
                {"bucket": 1, "t_ms": 61_000, "avg": 4.0, "max": 5.0, "min": 3.0, "n": 2}
            ]
        });
        update_stats_from_query(
            &mut stats,
            "stats_chart",
            &userdb_result("stats_chart", true, "", &payload),
        );
        let chart = stats.metrics_chart.expect("chart parsed");
        assert_eq!(chart.metric, "cpu");
        assert_eq!(chart.source, "engine");
        assert_eq!(chart.window_secs, 3600);
        assert_eq!(chart.series.len(), 2);
        assert_eq!(chart.series[1].avg, 4.0);
        assert_eq!(chart.series[1].t_ms, 61_000);
    }

    #[test]
    fn db_info_parses_targets_and_stats_detail() {
        let mut stats = GlobalStats::default();
        let payload = serde_json::json!({
            "targets": [
                {"id": "stats", "label": "stats", "path": "/tmp/stats.db", "exists": true,
                 "size_bytes": 2048,
                 "info": {"samples": 9, "oldest_ms": 100, "newest_ms": 200,
                          "metrics": 3, "retention_ms": 604800000}},
                {"id": "timeline", "label": "timeline", "path": "/tmp/timeline.db", "exists": false,
                 "size_bytes": 0}
            ]
        });
        update_stats_from_query(
            &mut stats,
            "db_info",
            &userdb_result("db_info", true, "", &payload),
        );
        assert!(stats.db_info_seen);
        assert_eq!(stats.db_targets.len(), 2);
        assert_eq!(stats.db_targets[0].id, "stats");
        assert_eq!(stats.db_targets[0].size_bytes, 2048);
        let detail = stats.db_targets[0].detail.as_ref().expect("stats detail");
        assert_eq!(detail.samples, 9);
        assert_eq!(detail.metrics, 3);
        assert_eq!(detail.retention_ms, 604_800_000);
        assert!(stats.db_targets[1].detail.is_none());
    }

    #[test]
    fn db_cleanup_preview_parses_and_cleanup_clears_it() {
        let mut stats = GlobalStats::default();
        let preview = serde_json::json!({
            "target": "stats", "older_than_days": 30, "count": 12
        });
        update_stats_from_query(
            &mut stats,
            "db_cleanup_preview",
            &userdb_result("db_cleanup_preview", true, "", &preview),
        );
        let p = stats.db_preview.as_ref().expect("preview");
        assert_eq!(p.older_than_days, 30);
        assert_eq!(p.count, 12);

        update_stats_from_query(
            &mut stats,
            "db_cleanup",
            &userdb_result("db_cleanup", true, "", &serde_json::json!({"target": "stats", "ok": true})),
        );
        assert!(stats.db_preview.is_none(), "a cleanup invalidates the preview");
    }

    #[test]
    fn metrics_chart_query_omits_an_empty_source() {
        let (id, sql) = metrics_chart_query("cpu", "", 3600, 80, 0);
        assert_eq!(id, "stats_chart");
        let v: serde_json::Value = serde_json::from_str(&sql).unwrap();
        assert_eq!(v["metric"], "cpu");
        assert_eq!(v["window_secs"], 3600);
        assert_eq!(v["buckets"], 80);
        assert!(v.get("source").is_none(), "empty source must be omitted");

        let (_id, sql) = metrics_chart_query("cpu", "engine", 3600, 80, 0);
        let v: serde_json::Value = serde_json::from_str(&sql).unwrap();
        assert_eq!(v["source"], "engine");
    }
}
