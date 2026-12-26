use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::app::{PendingPrompt, Window};

use crate::colors::ColorConfig;
use crate::db::{AuthorityTier, GlobalStats, ModuleStatus, ProfileStatus};
use crate::hotkeys::{Action, AdoptMode, HotkeyConfig};
use crate::windows::module_columns::{
    self, Align, Column, ColumnLayout, ColumnOverrides, ProfileColumn,
};

/// The engine row's status badge for this frame, if any.
///
/// BLOCKED (a missing required dependency) takes precedence over PAUSED: the
/// engine is held either way, but the CAUSE is what the operator needs to see.
/// The BLOCKED wording states what happens when the block clears, because that
/// is the one thing the operator cannot otherwise predict.
///
/// `connected` gates both (a disconnected TUI has no gate to report) and
/// `flash_on` is the blink phase, so the whole rule stays testable as one truth.
pub fn engine_badge(
    connected: bool,
    paused: bool,
    blocked_reason: Option<&str>,
    resume_when_unblocked: bool,
    flash_on: bool,
) -> Option<String> {
    if !connected || !flash_on {
        return None;
    }
    if blocked_reason.is_some() {
        return Some(if resume_when_unblocked {
            "BLOCKED (will resume on clear)".to_string()
        } else {
            "BLOCKED (will stay paused after clear)".to_string()
        });
    }
    if paused {
        return Some("PAUSED".to_string());
    }
    None
}

/// The label the engine row shows in the config editor's title bar. Not a
/// module name — the engine is not in the plugin list, and a row titled after
/// some module would be a lie.
const ENGINE_ROW_LABEL: &str = "engine";

/// What the engine row says once the operator has removed the engine from this
/// TUI. Not "disconnected": a disconnected engine is coming back on the client's
/// reconnect backoff, and a removed one is not. The row stays (it is where the
/// operator comes back to, via `E`) and says the one true thing about it.
const ENGINE_REMOVED_STATUS: &str = "no engine";

/// Row index of the ENGINE row in the grouped list. Row 0 is the `[ENGINE]`
/// group header; the engine row itself sits directly under it. Kept as a named
/// constant because the default selection lands here — the operator opens the
/// window onto the engine, not onto the header that merely names it.
pub const ENGINE_ROW: usize = 1;

/// The pipeline stage a group of rows belongs to, in pipeline order: input
/// (adapters) is the earliest, pre-process and in-process are the two middle
/// stages, post-process is the latest, and the engine is a thing apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Engine,
    Control,
    Adapters,
    PreProcess,
    InProcess,
    PostProcess,
}

/// What one row in the grouped list IS: a group header, the engine, or a
/// module. Split from [`GroupedRow`] so the row's SHAPE is matchable on its
/// own — a header is selectable but names no module, and the engine is the one
/// row the engine-only actions may fire from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A group's `[NAME]` header. DISPLAY-ONLY: it highlights when selected but
    /// navigation never lands on it (see [`next_selectable`]), and it names
    /// neither a module nor the engine — so the hint bar narrows to the
    /// window-level keys and module-scoped actions are refused.
    Header,
    /// The engine row. Selectable, not a module, and the one row the two
    /// engine-only actions (restart / remove) can fire from.
    Engine,
    /// A module row, by index into `GlobalStats::module_entries`.
    Module(usize),
}

/// One selectable row in the modules window's grouped list.
///
/// The list is a VIEW over `GlobalStats::module_entries`, grouped by pipeline
/// stage: the `[ENGINE]` header + engine row, then one header per non-empty
/// group followed by its modules, in stage order. `self.selected` indexes THIS
/// space, and `EntryKind::Module(_)` is the only kind that can yield a module
/// name, so a module-scoped action cannot silently fire on a header or the
/// engine row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupedRow {
    pub group: Group,
    pub kind: EntryKind,
}

/// The pipeline stage a module's reported `position` belongs to.
///
/// Mirrors the supervisor's `config_list_key`: `input` is the adapter group,
/// `preprocess`/`inprocess`/`postprocess` are the three pipeline stages,
/// `output` is treated as post-process (it is the engine's name for the stage
/// the message is in when it is handed to a post-processor), and anything
/// unknown falls into pre-process — the same default the engine's ordering
/// uses for a capability it does not recognise.
pub fn group_for_position(position: &str) -> Group {
    match position {
        "input" => Group::Adapters,
        "preprocess" => Group::PreProcess,
        "inprocess" => Group::InProcess,
        "postprocess" | "output" => Group::PostProcess,
        _ => Group::PreProcess,
    }
}

/// The index of the module this module is derived from, when its base is
/// present in the same snapshot. A missing/filtered base yields `None`, so the
/// derivative renders at the normal indent in its own stage group.
pub fn derived_base_index(stats: &GlobalStats, index: usize) -> Option<usize> {
    let base_name = stats
        .module_entries
        .get(index)?
        .derived_from
        .as_deref()
        .filter(|name| !name.is_empty())?;
    stats
        .module_entries
        .iter()
        .enumerate()
        .find_map(|(i, m)| (i != index && m.name == base_name).then_some(i))
}

/// The linked move unit for `name`: its root/base module followed by all
/// transitive `derived_from` descendants. The root is found by following
/// `derived_from` while the base is present in `stats` (a missing base or a
/// cycle stops the walk). Descendants are emitted depth-first with siblings
/// ordered deterministically by name, base first. Unknown names return
/// `[name]`.
pub fn linked_group_members(stats: &GlobalStats, name: &str) -> Vec<String> {
    let Some(selected) = stats.module_entries.iter().position(|m| m.name == name) else {
        return vec![name.to_string()];
    };
    let mut root = selected;
    let mut seen = vec![selected];
    while let Some(base_name) = stats.module_entries[root]
        .derived_from
        .as_deref()
        .filter(|n| !n.is_empty())
    {
        let Some(base) = stats
            .module_entries
            .iter()
            .position(|m| m.name == base_name)
        else {
            break;
        };
        if seen.contains(&base) {
            break;
        }
        seen.push(base);
        root = base;
        if seen.len() > stats.module_entries.len() {
            break;
        }
    }

    fn collect(
        stats: &GlobalStats,
        index: usize,
        emitted: &mut HashSet<usize>,
        out: &mut Vec<String>,
    ) {
        if !emitted.insert(index) {
            return;
        }
        let current = stats.module_entries[index].name.clone();
        out.push(current.clone());
        let mut children: Vec<usize> = stats
            .module_entries
            .iter()
            .enumerate()
            .filter(|(i, m)| {
                *i != index && m.derived_from.as_deref() == Some(current.as_str())
            })
            .map(|(i, _)| i)
            .collect();
        children.sort_by(|a, b| {
            stats.module_entries[*a]
                .name
                .cmp(&stats.module_entries[*b].name)
                .then(a.cmp(b))
        });
        for child in children {
            collect(stats, child, emitted, out);
        }
    }

    let mut out = Vec::new();
    let mut emitted = HashSet::new();
    collect(stats, root, &mut emitted, &mut out);
    out
}

/// How many levels deep a module is in a derived chain. A base module is 0, a
/// linked derivative is 1, a derivative of a derivative is 2, and so on. A
/// missing base or a cycle stops the walk.
pub fn module_depth(stats: &GlobalStats, index: usize) -> usize {
    let mut depth = 0usize;
    let mut current = index;
    let mut seen = vec![index];
    while let Some(base) = derived_base_index(stats, current) {
        if seen.contains(&base) {
            break;
        }
        seen.push(base);
        depth += 1;
        current = base;
        if depth > stats.module_entries.len() {
            break;
        }
    }
    depth
}

/// The module-column text for a row: linked derivatives are indented two
/// spaces per level under their base. The underlying module name (used for
/// actions and lookups) is unchanged.
pub fn module_display_name(stats: &GlobalStats, index: usize) -> String {
    let name = stats
        .module_entries
        .get(index)
        .map(|m| m.name.as_str())
        .unwrap_or("");
    format!("{}{}", "  ".repeat(module_depth(stats, index)), name)
}

/// The group a module is displayed in. A linked derivative follows its base
/// into the base's stage group; an unlinked one uses its own reported stage.
fn effective_module_group(stats: &GlobalStats, index: usize) -> Group {
    let mut root = index;
    let mut seen = vec![index];
    while let Some(base) = derived_base_index(stats, root) {
        if seen.contains(&base) {
            break;
        }
        seen.push(base);
        root = base;
    }
    let module = &stats.module_entries[root];
    if module.is_control {
        Group::Control
    } else {
        group_for_position(&module.position)
    }
}

/// The non-engine groups, in pipeline order.
const PIPELINE_GROUPS: [Group; 5] = [
    Group::Control,
    Group::Adapters,
    Group::PreProcess,
    Group::InProcess,
    Group::PostProcess,
];

impl GroupedRow {
    /// The index into `module_entries`, or `None` for a header or the engine.
    pub fn module_index(self) -> Option<usize> {
        match self.kind {
            EntryKind::Module(i) => Some(i),
            _ => None,
        }
    }

    /// The module name this row names, or `None` for a header or the engine.
    ///
    /// `None` is the point: a header names a stage and the engine is not a
    /// module, so a caller that needs a module has nothing to do here.
    /// Handing back a neighbouring row's name instead is how "stop" ends up
    /// killing a module nobody selected.
    pub fn module_name(self, stats: &GlobalStats) -> Option<String> {
        self.module_index()
            .and_then(|i| stats.module_entries.get(i))
            .map(|m| m.name.clone())
    }

    /// Whether this row is the engine row (not a header, and not a module).
    pub fn is_engine(self) -> bool {
        matches!(self.kind, EntryKind::Engine)
    }

    /// Whether this row is a group header.
    pub fn is_header(self) -> bool {
        matches!(self.kind, EntryKind::Header)
    }
}

/// The ordered selectable rows for the current stats: the `[ENGINE]` header
/// and the engine row, then — in pipeline order — every group's header (even
/// when the group is empty) followed by its modules.
///
/// Every group header is ALWAYS present, empty or not, so the operator sees
/// the full pipeline shape at a glance and knows a stage exists even when no
/// module sits in it yet. The engine header and row are unconditional, so the
/// list is never empty — there is always the engine to sit on and look at.
pub fn grouped_rows(stats: &GlobalStats) -> Vec<GroupedRow> {
    let mut rows = Vec::new();
    rows.push(GroupedRow {
        group: Group::Engine,
        kind: EntryKind::Header,
    });
    rows.push(GroupedRow {
        group: Group::Engine,
        kind: EntryKind::Engine,
    });
    for group in PIPELINE_GROUPS {
        let members: Vec<usize> = stats
            .module_entries
            .iter()
            .enumerate()
            .filter(|(i, _)| effective_module_group(stats, *i) == group)
            .map(|(i, _)| i)
            .collect();
        // Fixed stages are alphabetical by root/base module name (derived
        // modules follow their base, siblings by name). In-process preserves
        // the engine's chain order while keeping each linked base + descendant
        // subtree together as one contiguous block, ordered by the earliest
        // chain position its members occupy. The groups are built HERE so
        // render and `self.selected` index the same order.
        // [CONTROL] only appears when control surfaces exist; unlike the
        // pipeline stages, an empty control group adds no header.
        if group == Group::Control && members.is_empty() {
            continue;
        }
        rows.push(GroupedRow {
            group,
            kind: EntryKind::Header,
        });
        let member_set: HashSet<usize> = members.iter().copied().collect();
        let mut emitted: HashSet<usize> = HashSet::new();
        fn emit_subtree(
            stats: &GlobalStats,
            members: &[usize],
            emitted: &mut HashSet<usize>,
            mi: usize,
            out: &mut Vec<usize>,
        ) {
            if !emitted.insert(mi) {
                return;
            }
            out.push(mi);
            let mut children: Vec<usize> = members
                .iter()
                .copied()
                .filter(|candidate| {
                    *candidate != mi
                        && !emitted.contains(candidate)
                        && derived_base_index(stats, *candidate) == Some(mi)
                })
                .collect();
            children.sort_by(|a, b| {
                stats.module_entries[*a]
                    .name
                    .cmp(&stats.module_entries[*b].name)
                    .then(a.cmp(b))
            });
            for child in children {
                emit_subtree(stats, members, emitted, child, out);
            }
        }
        fn collect_subtree_indices(
            stats: &GlobalStats,
            members: &[usize],
            mi: usize,
            seen: &mut HashSet<usize>,
            out: &mut Vec<usize>,
        ) {
            if !seen.insert(mi) {
                return;
            }
            out.push(mi);
            for candidate in members.iter().copied() {
                if derived_base_index(stats, candidate) == Some(mi) {
                    collect_subtree_indices(stats, members, candidate, seen, out);
                }
            }
        }
        let mut roots: Vec<usize> = members
            .iter()
            .copied()
            .filter(|mi| {
                derived_base_index(stats, *mi)
                    .map(|parent| !member_set.contains(&parent))
                    .unwrap_or(true)
            })
            .collect();
        if group == Group::InProcess {
            let chain_pos: HashMap<usize, usize> = members
                .iter()
                .enumerate()
                .map(|(i, mi)| (*mi, i))
                .collect();
            let block_pos = |root: usize| -> usize {
                let mut indices = Vec::new();
                let mut seen = HashSet::new();
                collect_subtree_indices(stats, &members, root, &mut seen, &mut indices);
                indices
                    .iter()
                    .filter_map(|mi| chain_pos.get(mi).copied())
                    .min()
                    .unwrap_or(usize::MAX)
            };
            roots.sort_by(|a, b| {
                block_pos(*a)
                    .cmp(&block_pos(*b))
                    .then_with(|| stats.module_entries[*a].name.cmp(&stats.module_entries[*b].name))
                    .then(a.cmp(b))
            });
        } else {
            roots.sort_by(|a, b| {
                stats.module_entries[*a]
                    .name
                    .cmp(&stats.module_entries[*b].name)
                    .then(a.cmp(b))
            });
        }
        let mut ordered: Vec<usize> = Vec::with_capacity(members.len());
        for mi in roots {
            emit_subtree(stats, &members, &mut emitted, mi, &mut ordered);
        }
        // Cycles (or anything deferred without a root) still render once, in
        // engine order, rather than disappearing from the list.
        for &mi in &members {
            if !emitted.contains(&mi) {
                emit_subtree(stats, &members, &mut emitted, mi, &mut ordered);
            }
        }
        for mi in ordered {
            rows.push(GroupedRow {
                group,
                kind: EntryKind::Module(mi),
            });
        }
    }
    rows
}

/// One display line of the grouped list: a real row, or the blank separator
/// line that separates groups.
///
/// Blank separators are SPACING, not rows: selection never lands on them and
/// they are absent from the row model entirely. They exist only here, in the
/// display model, because they still consume a screen line — and it is the
/// screen lines the scroll arithmetic must count or a row near a group
/// boundary silently falls off the bottom of the viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupedLine {
    Blank,
    Row { index: usize },
}

/// The full ordered list of display lines for `rows`: every row, plus a blank
/// separator before each group header that is not the first line of the list.
///
/// Rows and lines are deliberately NOT 1:1 — the same model the config editor
/// uses for its tree, where a section header costs a line that is not an
/// editable row. `self.scroll` and the render loop live in this space;
/// `self.selected` stays in row space and `grouped_selected_line` bridges the
/// two.
fn grouped_lines(rows: &[GroupedRow]) -> Vec<GroupedLine> {
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_header() && i > 0 {
            out.push(GroupedLine::Blank);
        }
        out.push(GroupedLine::Row { index: i });
    }
    out
}

/// The display-line index of the selected row, or 0 when it is not in the list.
fn grouped_selected_line(lines: &[GroupedLine], selected: usize) -> usize {
    lines
        .iter()
        .position(|l| matches!(l, GroupedLine::Row { index } if *index == selected))
        .unwrap_or(0)
}

/// The display label for a group header. Every header sits at the SAME 2-space
/// base as the module rows beneath it — the mock's extra indent on the nested
/// pipeline stages was dropped once the status column aligned, so a header and
/// its modules read as one column, not two.
fn header_label(group: Group) -> String {
    let name = match group {
        Group::Engine => "ENGINE",
        Group::Control => "CONTROL",
        Group::Adapters => "ADAPTERS",
        Group::PreProcess => "PRE-PROCESS",
        Group::InProcess => "IN-PROCESS",
        Group::PostProcess => "POST-PROCESS",
    };
    format!("  [{name}]")
}

/// Format a rolling average (ms) for the right-aligned ms column.
///
/// Sub-millisecond values read as `<1ms` (a blank tick means "under a
/// millisecond", which is the resolution the engine reports at); everything
/// else is one decimal with a unit, e.g. `15.7ms`. `None` (a module that has
/// not completed a message yet) renders as a blank.
fn format_ms(avg_ms: Option<f32>) -> String {
    match avg_ms {
        None => String::new(),
        Some(v) if v < 1.0 => "<1ms".to_string(),
        Some(v) => format!("{v:.1}ms"),
    }
}

/// Format engine-reported round-trip latency for the PING column. Unknown,
/// zero, or offline modules read as `-`; a positive value reads as `<n>ms`.
fn format_ping(ping_ms: Option<u32>) -> String {
    match ping_ms {
        Some(v) if v > 0 => format!("{v}ms"),
        _ => "-".to_string(),
    }
}

/// Compact elapsed time since a module was last contacted: `Ns`, `Nm`, `Nh`,
/// `Nd`. Missing data (no tick yet, or the engine never reported the module)
/// reads as `—`.
fn format_last_contact(last_tick_ms: Option<i64>, last_seen_ms: Option<i64>) -> String {
    let (Some(now), Some(seen)) = (last_tick_ms, last_seen_ms) else {
        return "—".to_string();
    };
    let secs = (now - seen).max(0) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// The Last-contact cell for this frame. When the operator turned off
/// `refresh_while_unfocused` and this window is not focused, the value is
/// masked with `…`; the engine keeps ticking underneath either way.
fn last_contact_cell(
    refresh_while_unfocused: bool,
    focused: bool,
    last_tick_ms: Option<i64>,
    last_seen_ms: Option<i64>,
) -> String {
    if !refresh_while_unfocused && !focused {
        "…".to_string()
    } else {
        format_last_contact(last_tick_ms, last_seen_ms)
    }
}

/// Format approximate resident memory for the right-aligned RAM column.
/// Unknown (`None`) reads blank — an offline module simply has no figure, so it
/// never masquerades as using zero bytes. Below 1 GiB is rounded to whole MB; at
/// or above it is one decimal in GB. Both units are base 1024.
fn format_ram(bytes: Option<u64>) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    let Some(bytes) = bytes else {
        return String::new();
    };
    if bytes < GIB {
        format!("{} MB", (bytes as f64 / MIB as f64).round() as u64)
    } else {
        format!("{:.1} GB", bytes as f64 / GIB as f64)
    }
}

/// A minimal heat gauge for the RAM column: unknown is dim, a live process is
/// white, and only the really heavy process groups turn yellow/red.
fn ram_color(bytes: Option<u64>) -> Color {
    const GIB: u64 = 1024 * 1024 * 1024;
    match bytes {
        None => Color::DarkGray,
        Some(v) if v >= 2 * GIB => Color::Red,
        Some(v) if v >= GIB => Color::Yellow,
        Some(_) => Color::White,
    }
}

/// The points-cost marker for a module's per-use price, right-aligned in the
/// price column. `0` (free) shows a blank — the column only lights up when a
/// module actually costs points, so a free module reads as cleanly as an
/// ungated one. A nonzero price shows the number with a `p` suffix (points).
///
/// ASCII-only on purpose: every column in the row is padded by CHARACTER
/// count and the ms column must land on the same cell x for every row. A
/// fullwidth glyph (like `◆`) consumes 2 cells but 1 char, silently shifting
/// the ms column one cell right on every paid row.
fn format_price(price: u32) -> String {
    if price == 0 {
        String::new()
    } else {
        format!("{price}p")
    }
}

/// The rank gate for a module, shown as a tier name in the rank column.
///
/// The wire value is a 0-1 `min_rank`; the DISPLAY name comes from the shared
/// rank chart (the same one the engine gates on). `0.0` (no rank requirement)
/// shows blank, so the column only lights up for modules that actually gate on
/// rank — a free-of-rank module reads as cleanly as an ungated one. A rank in
/// `(0, 1]` shows the tier whose `min` it has reached (e.g. `0.4` → `gold`).
fn format_rank(min_rank: f32) -> String {
    if min_rank <= 0.0 {
        String::new()
    } else {
        crate::rank_chart::tier_name(min_rank)
    }
}

/// The colour for a processing time, so the ms column doubles as a heat gauge.
/// A simple if/else tree: the higher the latency, the more alarming the
/// colour. The thresholds are deliberately coarse — they mark the round-trip
/// cost bands the operator cares about, not a subtle gradient.
fn ms_color(avg_ms: Option<f32>) -> Color {
    let fallback = match avg_ms {
        None => Color::DarkGray,
        Some(v) if v < 6.0 => Color::Blue,
        Some(v) if v < 15.0 => Color::Green,
        Some(v) if v < 100.0 => Color::Yellow,
        Some(_) => Color::Red,
    };
    let band = match avg_ms {
        None => return fallback,
        Some(v) if v < 6.0 => "fast",
        Some(v) if v < 15.0 => "good",
        Some(v) if v < 100.0 => "warn",
        Some(_) => "slow",
    };
    crate::rank_chart::chart()
        .time_color(band)
        .unwrap_or(fallback)
}

/// The sum of the rolling averages of the modules in `group` — what the group
/// header reports as its "category average MS" and what the engine row reports
/// as the total pipeline time. A module with no timing yet contributes 0.
fn group_total_ms(stats: &GlobalStats, group: Group) -> f32 {
    stats
        .module_entries
        .iter()
        .filter(|m| group_for_position(&m.position) == group)
        .map(|m| m.avg_ms.unwrap_or(0.0))
        .sum()
}

/// The engine row's end-to-end total: every module's rolling average summed.
fn engine_total_ms(stats: &GlobalStats) -> f32 {
    group_total_ms(stats, Group::Adapters)
        + group_total_ms(stats, Group::PreProcess)
        + group_total_ms(stats, Group::InProcess)
        + group_total_ms(stats, Group::PostProcess)
}

/// Colour for a module's NAME cell: selection stays black-on-cyan, otherwise
/// local modules stay white (white = running locally) and only remote module
/// aliases use the node's quaternion hex `color`.
fn module_name_color(color: &str, is_selected: bool, is_remote: bool) -> Color {
    if is_selected {
        Color::Black
    } else if is_remote {
        parse_hex_color(color).unwrap_or(Color::White)
    } else {
        Color::White
    }
}

/// Parse a `#rrggbb` string into an RGB terminal colour, or `None` when the
/// value is not exactly six hex digits.
fn parse_hex_color(value: &str) -> Option<Color> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

/// A freshly generated `#rrggbb` colour for a new profile, derived from a
/// UUIDv7 so it does not need a separate RNG dependency.
fn random_hex_color() -> String {
    let bytes = uuid::Uuid::now_v7().into_bytes();
    format!("#{:02x}{:02x}{:02x}", bytes[0], bytes[1], bytes[2])
}

/// One dynamic column per engine profile, in profile order. The label is the
/// profile's abbreviation, falling back to the first three characters of its
/// name.
fn profile_columns(stats: &GlobalStats) -> Vec<Column> {
    if !stats.profiles.is_empty() {
        return stats
            .profiles
            .iter()
            .map(|profile| {
                let label = if profile.abbr.trim().is_empty() {
                    profile.name.chars().take(3).collect()
                } else {
                    profile.abbr.clone()
                };
                Column::Profile(ProfileColumn {
                    name: profile.name.clone(),
                    label,
                })
            })
            .collect();
    }
    // Fallback before `profile_list` lands: every `module_list` row carries the
    // same `profile_styles` map (name -> {abbr, color}) for ALL profiles, so the
    // per-profile columns still appear from that data.
    let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for module in &stats.module_entries {
        names.extend(module.profile_styles.keys().cloned());
    }
    if !stats.active_profile.is_empty() {
        names.insert(stats.active_profile.clone());
    }
    let rank = |n: &str| match n {
        "not_live" => 0usize,
        "currently_live" => 1,
        _ => 2,
    };
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.cmp(b)));
    names
        .into_iter()
        .map(|name| {
            let label = stats
                .module_entries
                .iter()
                .find_map(|m| m.profile_styles.get(&name).map(|(a, _)| a.clone()))
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| name.chars().take(3).collect());
            Column::Profile(ProfileColumn { name, label })
        })
        .collect()
}

/// The full ordered column set for this frame: the operator's fixed-column
/// order with one profile column per engine profile inserted right after RAM,
/// their historical spot.
fn ordered_columns(column_order: &[Column], stats: &GlobalStats) -> Vec<Column> {
    let mut columns = column_order.to_vec();
    let insert_at = columns
        .iter()
        .position(|c| c == &Column::Ram)
        .map(|i| i + 1)
        .unwrap_or(columns.len());
    for (i, column) in profile_columns(stats).into_iter().enumerate() {
        columns.insert(insert_at + i, column);
    }
    columns
}

/// The natural width of each module-table column for this frame, measured from
/// every module row, the engine row and the group headers. Computing it once
/// per frame keeps the columns from moving as the list scrolls.
fn natural_column_widths(
    stats: &GlobalStats,
    prompts_waiting: &std::collections::HashSet<&str>,
) -> HashMap<Column, usize> {
    let mut natural: HashMap<Column, usize> = HashMap::new();
    let mut grow = |column: Column, text: &str| {
        let width = module_columns::display_width(text);
        let entry = natural.entry(column).or_insert(0);
        *entry = (*entry).max(width);
    };

    for (mi, module) in stats.module_entries.iter().enumerate() {
        let status = if prompts_waiting.contains(module.name.as_str()) {
            "waiting for prompt"
        } else {
            module.status.as_str()
        };
        let display_name = module_display_name(stats, mi);
        grow(Column::Module, &display_name);
        if !prompts_waiting.contains(module.name.as_str()) && module_is_building(module) {
            let pct = module.build_percent.unwrap_or(0).min(100);
            grow(
                Column::Status,
                &format!("building {}% {}", pct, " ".repeat(BUILD_BAR_CELLS)),
            );
        } else {
            grow(Column::Status, status);
        }
        grow(Column::Role, authority_tag(module.authority));
        let rank = format_rank(module.min_rank);
        grow(Column::Rank, &rank);
        let price = format_price(module.price);
        grow(Column::Cost, &price);
        grow(Column::LiveOnly, if module.live_only { "L" } else { "" });
        grow(Column::Autostart, if module.autostart { "A" } else { "" });
        grow(Column::Semver, &module.version);
        grow(Column::Git, &module.git_commit);
        let ms = format_ms(module.avg_ms);
        grow(Column::Time, &ms);
        let contact = format_last_contact(stats.last_tick_ms, stats.last_seen_for(&module.name));
        grow(Column::LastContact, &contact);
        grow(Column::Ping, &format_ping(module.ping_ms));
        grow(Column::Ram, &format_ram(module.ram_bytes));
    }

    grow(Column::Module, "cockatiel-engine");
    let engine_status = if stats.engine_removed {
        ENGINE_REMOVED_STATUS
    } else {
        stats.engine_status.as_str()
    };
    grow(Column::Status, engine_status);
    grow(Column::Semver, &stats.engine_version);
    grow(Column::Git, &stats.engine_git_commit);
    let total_ms = engine_total_ms(stats);
    let total_text = format_ms(Some(total_ms));
    grow(Column::Time, &total_text);
    grow(Column::Ram, &format_ram(stats.engine_ram_bytes));

    for group in PIPELINE_GROUPS {
        let name = header_label(group);
        grow(Column::Module, &name);
        let sum = format_ms(Some(group_total_ms(stats, group)));
        grow(Column::Time, &sum);
    }

    for column in profile_columns(stats) {
        let width = module_columns::natural_width(column.clone(), ["●"]);
        natural.insert(column, width);
    }

    natural
}

/// Append `text` at absolute row offset `x`, filling any gap with `gap_style`
/// first. Every text argument has already been fitted to its column, so the
/// cursor can only move forward and the line can only end inside the pane.
fn push_cell_at(
    spans: &mut Vec<Span<'static>>,
    cursor: &mut usize,
    x: usize,
    gap_style: Style,
    text: String,
    style: Style,
) {
    if x > *cursor {
        spans.push(Span::styled(" ".repeat(x - *cursor), gap_style));
    }
    *cursor = x + module_columns::display_width(&text);
    spans.push(Span::styled(text, style));
}


/// Style a fitted SEMVER cell with subtle pastel major/minor/patch colours.
/// Dots, padding and any overflow marker keep the base style.
fn semver_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    let chart = crate::rank_chart::chart();
    let colours = [
        chart
            .semver_color(0)
            .unwrap_or(Color::Rgb(255, 168, 168)),
        chart
            .semver_color(1)
            .unwrap_or(Color::Rgb(168, 230, 168)),
        chart
            .semver_color(2)
            .unwrap_or(Color::Rgb(168, 192, 255)),
    ];
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut part = 0usize;
    let flush = |buf: &mut String, part: usize, out: &mut Vec<Span<'static>>| {
        if buf.is_empty() {
            return;
        }
        let style = colours
            .get(part)
            .map(|c| base.fg(*c))
            .unwrap_or(base);
        out.push(Span::styled(std::mem::take(buf), style));
    };
    for ch in text.chars() {
        if ch == '.' {
            flush(&mut buf, part, &mut out);
            out.push(Span::styled(".".to_string(), base));
            part = part.saturating_add(1);
        } else {
            buf.push(ch);
        }
    }
    flush(&mut buf, part, &mut out);
    out
}

/// Width of the numeric build progress bar in terminal cells.
pub const BUILD_BAR_CELLS: usize = 10;

/// Whether a module row should render build progress. The engine's `building`
/// flag is authoritative; the `building` status is kept as a fallback for older
/// engines/overlays that only set the status.
fn module_is_building(module: &ModuleStatus) -> bool {
    module.building || module.status == "building"
}

/// Filled cells in the build progress bar: `floor(percent * 10 / 100)`.
pub fn build_bar_filled(percent: u32) -> usize {
    ((percent.min(100) as usize) * BUILD_BAR_CELLS / 100).min(BUILD_BAR_CELLS)
}

/// Render a building module's STATUS cell: optional `building NN%` label
/// followed by a 10-cell bar whose first `filled` cells are REVERSED. Returns
/// `None` when the column is narrower than the bar so the caller falls back to
/// the plain status text. The spans always occupy exactly `width` cells.
fn build_status_spans(
    module: &ModuleStatus,
    width: usize,
    base_style: Style,
) -> Option<Vec<Span<'static>>> {
    if width < BUILD_BAR_CELLS {
        return None;
    }
    let percent = module.build_percent.unwrap_or(0).min(100);
    let filled = build_bar_filled(percent);
    let full_label = format!("building {}% ", percent);
    let pct_label = format!("{}% ", percent);
    let label = if width >= module_columns::display_width(&full_label) + BUILD_BAR_CELLS {
        full_label
    } else if width >= module_columns::display_width(&pct_label) + BUILD_BAR_CELLS {
        pct_label
    } else {
        String::new()
    };
    let label_width = module_columns::display_width(&label);
    let bar_width = BUILD_BAR_CELLS.min(width.saturating_sub(label_width));
    let mut spans = Vec::new();
    if !label.is_empty() {
        spans.push(Span::styled(label, base_style));
    }
    for i in 0..bar_width {
        let style = if i < filled {
            base_style.add_modifier(Modifier::REVERSED)
        } else {
            base_style
        };
        spans.push(Span::styled("█", style));
    }
    let used = label_width + bar_width;
    if used < width {
        spans.push(Span::styled(" ".repeat(width - used), base_style));
    }
    Some(spans)
}

/// The direction a Shift+arrow moves a module through the pipeline stages.
///
/// Named for the pipeline, not the key: "earlier" (toward pre-process) is what
/// Shift+up asks for and "later" (toward post-process) is what Shift+down asks
/// for, but the function is really about stage order, so it is the order that
/// is named. Carried inside `Action::MoveModuleStage` as the ONLY thing the
/// window can know about the move; where the direction lands is decided by the
/// supervisor, which owns the engine's chain order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StageDirection {
    /// Shift+up: toward an earlier stage (post → in → pre).
    Earlier,
    /// Shift+down: toward a later stage (pre → in → post).
    Later,
}

/// The authority-gate tag (`user`/`sponsor`/`mod`/`admin`/`owner`) shown on
/// every module row after the status. A value outside the known gate levels
/// reads as the least-privileged tag, exactly as the row always rendered it.
fn authority_tag(authority: u32) -> &'static str {
    match authority {
        4 => "owner",
        3 => "admin",
        2 => "mod",
        1 => "sponsor",
        _ => "user",
    }
}

/// The colour a role's tag renders in, so the authority ladder reads at a
/// glance. The scale is 0=user, 1=sponsor, 2=mod, 3=admin, 4=owner; anything
/// else falls back to the plain user grey.
fn authority_color(authority: u32) -> Color {
    let tag = authority_tag(authority);
    crate::rank_chart::chart().role_color(tag).unwrap_or(match authority {
        4 => Color::Red,
        3 => Color::Magenta,
        2 => Color::Blue,
        1 => Color::Green,
        _ => Color::DarkGray,
    })
}

/// Clamp a stored selection into a list of `total` rows.
pub fn clamp_selected(selected: usize, total: usize) -> usize {
    if total == 0 {
        0
    } else {
        selected.min(total - 1)
    }
}

/// The next SELECTABLE row index from `selected`, walking `dir` (1 = down,
/// -1 = up) through `rows` while skipping group headers.
///
/// Headers are display-only: navigation must never LAND on one, so the walk
/// stops at the first non-header. When the walk runs off the end of the list
/// (the trailing `[IN-PROCESS]`/`[POST-PROCESS]` headers are always present,
/// empty or not, so the boundary row IS a header), it settles on the last
/// selectable row in the walked direction rather than on the header. Clamped at
/// both ends — a press at the top or bottom holds the current row instead of
/// wrapping or landing on a header.
pub fn next_selectable(selected: usize, total: usize, rows: &[GroupedRow], dir: i32) -> usize {
    if total == 0 {
        return 0;
    }
    // Walk in the direction, skipping headers...
    let mut i = selected as i32 + dir;
    while i >= 0 && i < total as i32 {
        if !rows[i as usize].is_header() {
            return i as usize;
        }
        i += dir;
    }
    // ...and off the end: the boundary is a header, so fall back to the nearest
    // selectable row in the walked direction (the last module, or the engine).
    let mut j = if dir > 0 { total as i32 - 1 } else { 0 };
    while j >= 0 && j < total as i32 {
        if !rows[j as usize].is_header() {
            return j as usize;
        }
        j -= dir;
    }
    // No selectable row at all — cannot happen while the engine row exists.
    selected
}

/// The scroll offset that keeps row `selected` inside a `visible`-row viewport
/// over a list of `total` rows, given the current `scroll`.
///
/// A pure function on purpose. This arithmetic used to be inline in the
/// renderer with `self.selected` indexing `module_entries` directly; adding the
/// engine row shifted the index space underneath it, and the failure mode is
/// silent — a list that scrolls wrong, or a selection that drifts off the
/// viewport. One tested truth beats three inline `min()`s.
pub fn scroll_for(selected: usize, scroll: usize, visible: usize, total: usize) -> usize {
    // Keep a SCROLL_MARGIN-row band at the top and bottom of the viewport: the
    // cursor moves freely through the middle and only when it enters the band
    // does the list scroll behind it, holding the cursor in place. Shares the
    // editor list's margin logic so both lists scroll identically.
    editor_scroll_for(selected, scroll, visible, SCROLL_MARGIN, total)
}

/// A module's minimap marker: a fault, an unanswered prompt, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MinimapMarker {
    Error,
    Prompt,
    Both,
}

/// Whether a module is in a FAULT state the minimap should mark red.
///
/// `offline`, `disconnected`, `stopped`, `starting`, `building` and
/// `restarting` are lifecycle states, not faults — a stopped module is a
/// deliberate act and a restarting one is coming back. Only a dead process
/// (`!alive`), an explicit error/crash, or a failed startup is an error.
pub fn module_error(module: &ModuleStatus) -> bool {
    !module.alive
        || module.status == "error"
        || module.status == "crashed"
        || module.status.starts_with("startup failed")
}

/// The minimap's `(height, thumb_start, thumb_len)` for a list of `total`
/// display lines in a `visible`-line viewport scrolled by `scroll`.
///
/// The strip is always at most as tall as the viewport, so it never draws past
/// the module list into the sections below it. A list shorter than the viewport
/// has a thumb covering every row; a longer one gets a proportional thumb of at
/// least one cell, placed from the scroll offset.
pub fn minimap_geometry(total: usize, visible: usize, scroll: usize) -> (usize, usize, usize) {
    let height = visible.min(total);
    if height == 0 {
        return (0, 0, 0);
    }
    if total <= visible {
        return (height, 0, height);
    }
    let thumb_len = height
        .saturating_mul(visible)
        .div_ceil(total)
        .max(1)
        .min(height);
    let span = height - thumb_len;
    let denom = total - visible;
    let thumb_start = scroll
        .min(denom)
        .saturating_mul(span)
        .checked_div(denom)
        .unwrap_or(0);
    (height, thumb_start.min(span), thumb_len)
}

/// Map a display-line index onto a minimap strip row.
fn minimap_line_row(line: usize, total: usize, height: usize) -> usize {
    if total <= 1 || height <= 1 {
        0
    } else {
        (line.saturating_mul(height - 1)) / (total - 1)
    }
}

/// Resolve one marker per strip row, aggregating every module that maps there.
///
/// If any module at a row has both an error and a waiting prompt — even when
/// they are different modules sharing the compressed cell — the row is `Both`,
/// so neither condition is lost.
fn minimap_markers(
    stats: &GlobalStats,
    rows: &[GroupedRow],
    lines: &[GroupedLine],
    prompts_waiting: &std::collections::HashSet<&str>,
    height: usize,
) -> Vec<Option<MinimapMarker>> {
    if height == 0 {
        return Vec::new();
    }
    let mut has_error = vec![false; height];
    let mut has_prompt = vec![false; height];
    for (line, entry) in lines.iter().enumerate() {
        let GroupedLine::Row { index } = *entry else {
            continue;
        };
        let EntryKind::Module(mi) = rows[index].kind else {
            continue;
        };
        let module = &stats.module_entries[mi];
        let row = minimap_line_row(line, lines.len(), height);
        if module_error(module) {
            has_error[row] = true;
        }
        if prompts_waiting.contains(module.name.as_str()) {
            has_prompt[row] = true;
        }
    }
    (0..height)
        .map(|row| match (has_error[row], has_prompt[row]) {
            (true, true) => Some(MinimapMarker::Both),
            (true, false) => Some(MinimapMarker::Error),
            (false, true) => Some(MinimapMarker::Prompt),
            (false, false) => None,
        })
        .collect()
}

/// The window hint bar's action labels for one selected row.
///
/// `HotkeyConfig::format_window` APPENDS every binding in the window's map that
/// the order list did not name, so a bar that narrows to the selected row has
/// to go through `format_window_selected` — otherwise the "hidden" actions
/// print anyway and the narrowing is a lie.
///
/// `engine_removed` narrows the engine row a second time, for the same reason:
/// after the operator removes the engine there is no connection to restart and
/// no engine to detach, and offering keys whose press can only be refused is a
/// bar that lies about the row it is describing.
fn hint_labels(row: GroupedRow, _engine_removed: bool) -> &'static [&'static str] {
    match row.kind {
        // A group header names a stage, not a module and not the engine, so
        // only window-level actions apply.
        EntryKind::Header => &["add", "profiles", "popout"],
        EntryKind::Engine => &["add", "profiles", "popout"],
        EntryKind::Module(_) => &["add", "test", "profiles", "copy", "del", "popout"],
    }
}

/// Whether a saved engine config key takes effect on its own, or only after the
/// engine restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reload {
    /// The running engine re-reads it without being restarted.
    HotReload,
    /// The running engine keeps the old value until it restarts.
    NeedsRestart,
}

/// One engine config key and the reason for its classification.
///
/// Data, not a comment beside a log line: the reason is what gets printed in
/// the post-save warning, so the operator is told WHY a change is not live yet
/// instead of only being told that it is not.
///
/// Grounded in the engine rather than guessed. In
/// `cockatiel_engine-rs/src/config.rs`, `get_config` re-reads `config.json`
/// only when the file's SIZE changed, and the 3s config-poll task in
/// `main.rs` pushes only the three pre/in/post ordering lists into the
/// orchestrator. Everything else is consumed once, on the startup path.
struct EngineConfigKey {
    /// A `config.json` TOP-LEVEL key, or a `.env` variable name.
    key: &'static str,
    reload: Reload,
    /// Printed verbatim in the save warning.
    why: &'static str,
}

const ENGINE_CONFIG_KEYS: &[EngineConfigKey] = &[
    EngineConfigKey {
        key: "inputs",
        reload: Reload::HotReload,
        why: "re-read for every input broadcast",
    },
    EngineConfigKey {
        key: "preprocessModules",
        reload: Reload::HotReload,
        why: "the config poll task pushes the pre-process chain every 3s",
    },
    EngineConfigKey {
        key: "inprocessModules",
        reload: Reload::HotReload,
        why: "the config poll task pushes the in-process chain every 3s",
    },
    EngineConfigKey {
        key: "postprocessModules",
        reload: Reload::HotReload,
        why: "the config poll task pushes the post-process chain every 3s",
    },
    EngineConfigKey {
        // Read live, per request, by the `engine_shutdown` branch via
        // `get_config(config_state)`. This one matters more than its size
        // suggests: the flag exists so the operator can allow the engine to be
        // stopped over the wire, and telling them to restart the engine to
        // apply it would be actively counterproductive — the restart is the
        // very thing they are being told they need in order to avoid being
        // asked to restart.
        key: "shutdown_on_request",
        reload: Reload::HotReload,
        why: "read live on every shutdown request, no restart needed",
    },
    EngineConfigKey {
        key: "command_token",
        reload: Reload::HotReload,
        why: "read live via get_config on every ingest, command registration, standalone command and help",
    },
    EngineConfigKey {
        // `TcpListener::bind(format!("{}:{}", bind_ip, config.port))` runs once
        // on the startup path; nothing rebinds the socket afterwards.
        key: "port",
        reload: Reload::NeedsRestart,
        why: "the listening socket is bound once at boot",
    },
    EngineConfigKey {
        // Read exactly once, at boot, by `config::start_paused` — and the
        // engine's own comment says the config poll task deliberately does not
        // touch it, because pausing is an operator action rather than a
        // setting. So an edit here changes the NEXT boot only.
        key: "start_paused",
        reload: Reload::NeedsRestart,
        why: "the boot gate is read once at startup, never by the config poll",
    },
    EngineConfigKey {
        // `ensure_secrets` resolves the PIN into `ConfigState.pin` at boot and
        // `verify_pin` compares every pairing request against that in-memory
        // value. Editing `.env` therefore does not change what the RUNNING
        // engine accepts, and a client that paired with the old PIN is what
        // has to reconnect anyway.
        key: "COCKATIEL_PIN",
        reload: Reload::NeedsRestart,
        why: "the PIN is resolved into memory at boot, and bound clients paired with the old one",
    },
    EngineConfigKey {
        // The JWT secret is handed to `AuthStore::new` once and used to verify
        // every token for the life of the process. Tokens already signed with
        // the old secret would stop verifying the moment it changed in place,
        // so this is a restart or a mass logout, not a live edit.
        key: "COCKATIEL_JWT_SECRET",
        reload: Reload::NeedsRestart,
        why: "the signing secret is loaded at boot, so tokens already issued with it stay valid only until restart",
    },
];

/// The verdict for a key that is not in the table: restart.
///
/// Deliberate, and the safe direction to be wrong in. "Not in the table" means
/// nobody has read the engine's code to prove the key is live, not that it is
/// live — and the engine's remaining settings really are boot-bound
/// (`timeline_database_*` builds the `DatabaseManager` once,
/// `max_connections` / `handshake_timeout_secs` size the listener once,
/// `module_probe_*` and `module_approval_policy` are read once by the module
/// manager, `recovery_grace_secs` is read once before its task). Same fail-safe
/// direction as `GlobalStats::pipeline_paused` defaulting to paused: being
/// wrong costs one restart, being wrong the other way costs an operator
/// believing a change is live when the running engine never looked at it.
const UNKNOWN_KEY_RELOAD: Reload = Reload::NeedsRestart;

/// The reason reported for a key that is not in the table.
const UNKNOWN_KEY_WHY: &str = "not a key the running engine is known to re-read";

/// How the engine will treat `key` once it has been saved: `key` is a
/// top-level `config.json` key or a `.env` variable name.
pub fn engine_key_reload(key: &str) -> Reload {
    ENGINE_CONFIG_KEYS
        .iter()
        .find(|k| k.key == key)
        .map(|k| k.reload)
        .unwrap_or(UNKNOWN_KEY_RELOAD)
}

/// The operator-facing reason for `key`'s classification, printed after a save.
pub fn engine_key_why(key: &str) -> &'static str {
    ENGINE_CONFIG_KEYS
        .iter()
        .find(|k| k.key == key)
        .map(|k| k.why)
        .unwrap_or(UNKNOWN_KEY_WHY)
}

/// An edited engine setting that will not take effect until the engine is
/// restarted, with the reason to show the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRestartNote {
    pub key: String,
    pub why: &'static str,
}

/// The modules window: engine row + module list, databases, platforms.
#[derive(Debug, Clone)]
pub struct ModulesWindow {

    /// First VISIBLE display line of the grouped list, in the same line space
    /// as the render loop (see [`GroupedLine`]).
    pub scroll: usize,

    /// The selected row of the grouped list: 0 is the `[ENGINE]` header,
    /// [`ENGINE_ROW`] is the engine, the rest are group headers and module
    /// rows. Always an index into that view, never into `module_entries`.
    /// Navigation keeps the selection on the engine row or a module row —
    /// headers are display-only (see [`next_selectable`]).
    pub selected: usize,

    /// Clickable region of the pending prompt's link, set during render.

    pub link_rect: Option<Rect>,

    pub link_url: Option<String>,

    /// Active config editor (takes over the window until Esc).

    editing: Option<ConfigEditor>,

    /// Module whose config was most recently saved by the editor (cleared on
    /// read) — lets the app warn that the module must be restarted.

    last_saved_module: Option<String>,

    /// Engine settings the editor most recently saved that will NOT take
    /// effect until the engine restarts (cleared on read). The engine mirror
    /// of `last_saved_module`: most of what the editor can change is re-read
    /// by the running engine, so this is a per-key list rather than a flag.

    last_saved_engine: Option<Vec<EngineRestartNote>>,

    /// Active add-module folder browser (`n`). Takes over the window until Esc,
    /// exactly like the config editor.

    browser: Option<ModuleBrowser>,

    /// Active modal dialog: the `A` autostart confirmation, the `C`/`R`
    /// cost/rank editors, or the `G` permissions popup. Consumes every key
    /// until it resolves or is cancelled, so the operator sees exactly what is
    /// about to be written.

    dialog: Option<ModuleDialog>,

    /// The column currently focused for resize/collapse, or `None` (normal row
    /// nav).

    pub column_selected: Option<Column>,

    /// Columns collapsed to a `*` header with blank cells.

    pub collapsed: HashSet<Column>,

    /// Manual width overrides from shift+left/right (absent = natural width).

    pub column_widths: HashMap<Column, usize>,

    /// Column display order (reorderable via drag-and-drop).

    pub column_order: Vec<Column>,

    /// The column being dragged by the header, plus the mouse column position.

    dragging_column: Option<(Column, u16)>,

    /// The column layout of the last rendered frame (for mouse hit-testing).

    last_columns: Option<ColumnLayout>,

    /// The header row's absolute screen rect from the last rendered frame.

    header_rect: Option<Rect>,

}

/// The modules window's modal dialog. `A` confirms an autostart toggle; `C` and
/// `R` are small text editors for the module's cost (points) and minimum-rank
/// (0-1) gates; `G` is the permissions popup.
#[derive(Debug, Clone)]
enum ModuleDialog {
    /// The `N` add chooser: "Local module" (folder browser) or "Remote node"
    /// (Remote Nodes panel). `selected` is 0 for local, 1 for remote.
    AddMenu { selected: usize },
    /// `A`: confirm toggling autostart to `enable`.
    Autostart { module: String, enable: bool },
    /// `Shift+L`: confirm toggling live-only to `enable`.
    LiveOnly { module: String, enable: bool },
    /// `C`: type a new price (points).
    Price { module: String, input: String },
    /// `R`: type a new minimum rank (0-1).
    Rank { module: String, input: String },
    /// `G`: pick one of the engine's authority tiers.
    Authority {
        module: String,
        tiers: Vec<AuthorityTier>,
        selected: usize,
    },
    /// `Shift+P`: manage module profiles. Carries a snapshot of the engine's
    /// profiles (updated on the next poll) and every discovered module name.
    Profiles {
        profiles: Vec<ProfileStatus>,
        active: String,
        module_names: Vec<String>,
        selected: usize,
    },
    /// Create or rename a profile: type a name, Enter submits.
    ProfileName {
        mode: ProfileNameMode,
        input: String,
        profiles: Vec<ProfileStatus>,
        active: String,
        module_names: Vec<String>,
        selected: usize,
    },
    /// Edit a profile's display abbreviation and colour. `create` marks the
    /// post-name step of the creator flow, whose save sends `profile_create`.
    ProfileStyle {
        profile: String,
        abbr: String,
        color: String,
        focus: usize,
        create: bool,
        profiles: Vec<ProfileStatus>,
        active: String,
        module_names: Vec<String>,
        selected: usize,
    },
    /// Confirm deleting a custom profile.
    ProfileDelete {
        profile: String,
        profiles: Vec<ProfileStatus>,
        active: String,
        module_names: Vec<String>,
        selected: usize,
    },
    /// Edit one profile's module membership: Space toggles, Enter saves.
    ProfileMembership {
        profile: String,
        profiles: Vec<ProfileStatus>,
        active: String,
        module_names: Vec<String>,
        checked: Vec<bool>,
        selected: usize,
    },
    /// `Shift+M`: inspect the managed databases and clean up stats samples.
    /// Carries the editable "older than N days" input and the two-step execute
    /// confirmation flag.
    Database { days_input: String, confirm: bool },
    /// A plain informational popup (e.g. "adapters cannot be disabled"). Any key
    /// dismisses it.
    Notice { message: String },
    /// `Shift+F`: remote node management panel. Holds a cached `node_list`
    /// snapshot updated by responses from the engine, the selection, and the
    /// active form (connect / listen / place / unplace).
    RemoteNodes(RemoteNodesState),
}

/// Whether a [`ModuleDialog::ProfileName`] is creating a new profile or renaming
/// an existing one.
#[derive(Debug, Clone)]
enum ProfileNameMode {
    Create,
    Rename(String),
}

#[derive(Debug, Clone, PartialEq)]
struct RemoteNodeInstance {
    module_name: String,
    state: String,
}

#[derive(Debug, Clone, PartialEq)]
struct RemoteNodeInfo {
    node_id: String,
    name: String,
    online: bool,
    pending: bool,
    approved: bool,
    address: String,
    placements: Vec<String>,
    instances: Vec<RemoteNodeInstance>,
    /// Catalogs advertised by the engine (`modules` / `available_modules`).
    /// `None` means the field was absent; `Some(vec![])` means the node
    /// reported an empty inventory.
    available_modules: Option<Vec<String>>,
}

impl RemoteNodeInfo {
    fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            self.name.trim().to_string()
        } else if !self.node_id.trim().is_empty() {
            short_node_id(&self.node_id)
        } else {
            "(unnamed)".to_string()
        }
    }

    fn display_address(&self) -> String {
        if self.address.trim().is_empty() {
            "—".to_string()
        } else {
            self.address.trim().to_string()
        }
    }

    fn placements_text(&self) -> String {
        if self.placements.is_empty() {
            "—".to_string()
        } else {
            self.placements.join(",")
        }
    }

    fn instances_text(&self) -> String {
        if self.instances.is_empty() {
            return "—".to_string();
        }
        self.instances
            .iter()
            .map(|i| {
                let name = if i.module_name.trim().is_empty() {
                    "?"
                } else {
                    i.module_name.trim()
                };
                let state = if i.state.trim().is_empty() {
                    "unknown"
                } else {
                    i.state.trim()
                };
                format!("{name}:{state}")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn short_node_id(node_id: &str) -> String {
    let trimmed = node_id.trim();
    let mut short: String = trimmed.chars().take(8).collect();
    if trimmed.chars().count() > 8 {
        short.push('…');
    }
    short
}

#[derive(Debug, Clone, PartialEq)]
struct RemoteStatus {
    text: String,
    error: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct PendingConnect {
    node_id: String,
    system_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum RemotePanelAction {
    AddRemoteNode,
    Refresh,
    ApprovePending,
    DenyPending,
    SetListenPort,
    Close,
}

const REMOTE_PANEL_ACTIONS: [RemotePanelAction; 6] = [
    RemotePanelAction::AddRemoteNode,
    RemotePanelAction::Refresh,
    RemotePanelAction::ApprovePending,
    RemotePanelAction::DenyPending,
    RemotePanelAction::SetListenPort,
    RemotePanelAction::Close,
];

impl RemotePanelAction {
    fn label(self) -> &'static str {
        match self {
            RemotePanelAction::AddRemoteNode => "[Add Remote Node]",
            RemotePanelAction::Refresh => "[Refresh]",
            RemotePanelAction::ApprovePending => "[Approve Pending]",
            RemotePanelAction::DenyPending => "[Deny Pending]",
            RemotePanelAction::SetListenPort => "[Set Listen Port]",
            RemotePanelAction::Close => "[Close]",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RemoteNodesState {
    nodes: Vec<RemoteNodeInfo>,
    pending: Vec<RemoteNodeInfo>,
    loaded: bool,
    /// Selection inside the node/pending list. `0..nodes.len()` are nodes, the
    /// rest are pending nodes in the approval section.
    selected: usize,
    /// Focus inside the action rows below the list. `None` keeps focus on the
    /// node list (and remembers the selected node/pending target while the
    /// operator navigates the actions).
    action_focus: Option<usize>,
    scroll: usize,
    status: Option<RemoteStatus>,
    form: Option<RemoteNodeForm>,
    /// Set when `node_connect` succeeded without an inline module catalog; the
    /// next `node_list` with that node's `modules`/`available_modules` opens
    /// the checklist.
    pending_connect: Option<PendingConnect>,
}

impl RemoteNodesState {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            pending: Vec::new(),
            loaded: false,
            selected: 0,
            action_focus: None,
            scroll: 0,
            status: None,
            form: None,
            pending_connect: None,
        }
    }

    fn list_len(&self) -> usize {
        self.nodes.len() + self.pending.len()
    }

    fn clamp_selection(&mut self) {
        let total = self.list_len();
        if total == 0 {
            self.selected = 0;
        } else if self.selected >= total {
            self.selected = total - 1;
        }
    }

    fn selected_node(&self) -> Option<&RemoteNodeInfo> {
        if self.selected < self.nodes.len() {
            self.nodes.get(self.selected)
        } else {
            None
        }
    }

    fn selected_pending(&self) -> Option<&RemoteNodeInfo> {
        if self.selected < self.nodes.len() {
            None
        } else {
            self.pending.get(self.selected - self.nodes.len())
        }
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(RemoteStatus {
            text: text.into(),
            error,
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
enum RemoteNodeForm {
    Connect(ConnectForm),
    Listen(ListenForm),
    Checklist(ChecklistForm),
}

#[derive(Debug, Clone, PartialEq)]
struct ConnectForm {
    host: String,
    port: String,
    name: String,
    focus: usize,
    edit_mode: bool,
}

impl Default for ConnectForm {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: String::new(),
            name: String::new(),
            focus: 0,
            edit_mode: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ListenForm {
    node_id: String,
    node_label: String,
    bind_addr: String,
    port: String,
    enabled: bool,
    focus: usize,
    edit_mode: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct ChecklistForm {
    node_id: String,
    system_name: String,
    modules: Vec<String>,
    checked: Vec<bool>,
    /// `0..modules.len()` are module rows, then `[Confirm]`, then `[Cancel]`.
    focus: usize,
}

fn parse_remote_port(text: &str) -> Result<u16, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Port is required".to_string());
    }
    match trimmed.parse::<u16>() {
        Ok(0) | Err(_) => Err("Port must be a number 1-65535".to_string()),
        Ok(p) => Ok(p),
    }
}

fn validate_remote_host(text: &str) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Host/IP is required".to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Err("Host/IP must not contain spaces".to_string());
    }
    Ok(trimmed.to_string())
}

impl RemoteNodeForm {
    fn focus_count(&self) -> usize {
        match self {
            RemoteNodeForm::Connect(_) => 5,
            RemoteNodeForm::Listen(_) => 5,
            RemoteNodeForm::Checklist(c) => c.modules.len() + 2,
        }
    }

    fn focus(&self) -> usize {
        match self {
            RemoteNodeForm::Connect(f) => f.focus,
            RemoteNodeForm::Listen(f) => f.focus,
            RemoteNodeForm::Checklist(f) => f.focus,
        }
    }

    fn set_focus(&mut self, focus: usize) {
        match self {
            RemoteNodeForm::Connect(f) => f.focus = focus,
            RemoteNodeForm::Listen(f) => f.focus = focus,
            RemoteNodeForm::Checklist(f) => f.focus = focus,
        }
    }

    fn is_text_focus(&self) -> bool {
        match self {
            RemoteNodeForm::Connect(f) => f.focus <= 2,
            RemoteNodeForm::Listen(f) => f.focus <= 1,
            RemoteNodeForm::Checklist(_) => false,
        }
    }

    fn is_toggle_focus(&self) -> bool {
        match self {
            RemoteNodeForm::Connect(_) => false,
            RemoteNodeForm::Listen(f) => f.focus == 2,
            RemoteNodeForm::Checklist(f) => f.focus < f.modules.len(),
        }
    }

    fn toggle_focus(&mut self) {
        match self {
            RemoteNodeForm::Connect(_) => {}
            RemoteNodeForm::Listen(f) => {
                if f.focus == 2 {
                    f.enabled = !f.enabled;
                }
            }
            RemoteNodeForm::Checklist(f) => {
                if let Some(on) = f.checked.get_mut(f.focus) {
                    *on = !*on;
                }
            }
        }
    }

    fn edit_mode(&self) -> bool {
        match self {
            RemoteNodeForm::Connect(f) => f.edit_mode,
            RemoteNodeForm::Listen(f) => f.edit_mode,
            RemoteNodeForm::Checklist(_) => false,
        }
    }

    fn set_edit_mode(&mut self, value: bool) {
        match self {
            RemoteNodeForm::Connect(f) => f.edit_mode = value,
            RemoteNodeForm::Listen(f) => f.edit_mode = value,
            RemoteNodeForm::Checklist(_) => {}
        }
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        match self {
            RemoteNodeForm::Connect(f) => match f.focus {
                0 => Some(&mut f.host),
                1 => Some(&mut f.port),
                2 => Some(&mut f.name),
                _ => None,
            },
            RemoteNodeForm::Listen(f) => match f.focus {
                0 => Some(&mut f.bind_addr),
                1 => Some(&mut f.port),
                _ => None,
            },
            RemoteNodeForm::Checklist(_) => None,
        }
    }

    fn push_char(&mut self, c: char) {
        if let Some(text) = self.text_mut() {
            text.push(c);
        }
    }

    fn backspace(&mut self) {
        if let Some(text) = self.text_mut() {
            text.pop();
        }
    }

    fn title(&self) -> String {
        match self {
            RemoteNodeForm::Connect(_) => "Add Remote Node".to_string(),
            RemoteNodeForm::Listen(f) => format!("Set Listen Port — {}", f.node_label),
            RemoteNodeForm::Checklist(f) => format!("Select Modules — {}", f.system_name),
        }
    }
}

fn remote_started_status(action: &Action) -> String {
    match action {
        Action::NodeConnect { host, port, .. } => format!("Connecting to {host}:{port}..."),
        Action::NodeSetListen { node_id, .. } => format!("Setting listen address for {node_id}..."),
        Action::NodeAddModules { .. } => "Adding remote modules...".to_string(),
        Action::NodeApprove(node_id) => format!("Approving {node_id}..."),
        Action::NodeDeny(node_id) => format!("Denying {node_id}..."),
        _ => "Working...".to_string(),
    }
}

fn json_str_field(v: &serde_json::Value, keys: &[&str]) -> String {
    for key in keys {
        match v.get(*key) {
            Some(serde_json::Value::String(s)) => return s.clone(),
            Some(serde_json::Value::Number(n)) => return n.to_string(),
            _ => {}
        }
    }
    String::new()
}

fn parse_remote_placements(v: Option<&serde_json::Value>) -> Vec<String> {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            serde_json::Value::Object(_) => {
                let name = json_str_field(item, &["alias", "module_name", "name", "module"]);
                (!name.trim().is_empty()).then(|| name.trim().to_string())
            }
            _ => None,
        })
        .collect()
}

fn parse_remote_instances(v: Option<&serde_json::Value>) -> Vec<RemoteNodeInstance> {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let value = serde_json::Value::Object(obj.clone());
            Some(RemoteNodeInstance {
                module_name: json_str_field(&value, &["module_name", "name", "module"]),
                state: json_str_field(&value, &["state", "status"]),
            })
        })
        .collect()
}

/// Parse a module catalog defensively. Returns `None` only when `v` is not an
/// array (the caller treats absent fields as "not reported yet"); an empty
/// array is `Some(vec![])`.
fn parse_remote_module_list(v: Option<&serde_json::Value>) -> Option<Vec<String>> {
    let arr = v?.as_array()?;
    let mut out: Vec<String> = Vec::new();
    for item in arr {
        let name = match item {
            serde_json::Value::String(s) => s.trim().to_string(),
            serde_json::Value::Object(_) => json_str_field(
                item,
                &["source_name", "module_name", "name", "module", "id"],
            )
            .trim()
            .to_string(),
            _ => String::new(),
        };
        if !name.is_empty() && !out.iter().any(|m| m == &name) {
            out.push(name);
        }
    }
    Some(out)
}

fn remote_node_modules_from_value(v: &serde_json::Value) -> Option<Vec<String>> {
    parse_remote_module_list(v.get("modules"))
        .or_else(|| parse_remote_module_list(v.get("available_modules")))
        .or_else(|| {
            v.get("inventory")
                .and_then(|inv| inv.get("modules"))
                .map(|m| parse_remote_module_list(Some(m)))
                .unwrap_or(None)
        })
}

fn parse_remote_node_value(v: &serde_json::Value, default_pending: bool) -> Option<RemoteNodeInfo> {
    match v {
        serde_json::Value::String(id) => {
            let id = id.trim().to_string();
            (!id.is_empty()).then(|| RemoteNodeInfo {
                node_id: id,
                name: String::new(),
                online: false,
                pending: default_pending,
                approved: !default_pending,
                address: String::new(),
                placements: Vec::new(),
                instances: Vec::new(),
                available_modules: None,
            })
        }
        serde_json::Value::Object(_) => Some(RemoteNodeInfo {
            node_id: json_str_field(v, &["node_id", "id"]),
            name: json_str_field(v, &["name", "hostname", "system_name"]),
            online: v.get("online").and_then(|x| x.as_bool()).unwrap_or(false),
            pending: v
                .get("pending")
                .and_then(|x| x.as_bool())
                .unwrap_or(default_pending),
            approved: v
                .get("approved")
                .and_then(|x| x.as_bool())
                .unwrap_or(!default_pending),
            address: json_str_field(v, &["address", "addr"]),
            placements: parse_remote_placements(v.get("placements")),
            instances: parse_remote_instances(v.get("instances")),
            available_modules: remote_node_modules_from_value(v),
        }),
        _ => None,
    }
}

fn parse_remote_nodes_payload(blob: &[u8]) -> Option<(Vec<RemoteNodeInfo>, Vec<RemoteNodeInfo>)> {
    let value: serde_json::Value = serde_json::from_slice(blob).ok()?;
    if let Some(arr) = value.as_array() {
        let nodes = arr
            .iter()
            .filter_map(|v| parse_remote_node_value(v, false))
            .collect();
        return Some((nodes, Vec::new()));
    }
    let nodes = value
        .get("nodes")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_remote_node_value(v, false))
                .collect()
        })
        .unwrap_or_default();
    let pending = value
        .get("pending")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_remote_node_value(v, true))
                .collect()
        })
        .unwrap_or_default();
    Some((nodes, pending))
}

#[derive(Debug, Clone, PartialEq)]
struct RemoteConnectResult {
    accepted: bool,
    node_id: String,
    system_name: String,
    warning: String,
    modules: Option<Vec<String>>,
}

fn parse_remote_connect_result(blob: &[u8]) -> Option<RemoteConnectResult> {
    let value: serde_json::Value = serde_json::from_slice(blob).ok()?;
    if !value.is_object() {
        return None;
    }
    let accepted = value
        .get("accepted")
        .and_then(|x| x.as_bool())
        .unwrap_or(true);
    let node_id = json_str_field(&value, &["node_id", "id"]).trim().to_string();
    let mut system_name = json_str_field(&value, &["system_name", "name", "hostname", "address"])
        .trim()
        .to_string();
    if system_name.is_empty() {
        system_name = node_id.clone();
    }
    let warning = json_str_field(&value, &["warning"]).trim().to_string();
    let modules = remote_node_modules_from_value(&value);
    Some(RemoteConnectResult {
        accepted,
        node_id,
        system_name,
        warning,
        modules,
    })
}

fn open_remote_checklist(
    state: &mut RemoteNodesState,
    node_id: String,
    system_name: String,
    modules: Vec<String>,
) {
    let checked = vec![false; modules.len()];
    state.form = Some(RemoteNodeForm::Checklist(ChecklistForm {
        node_id,
        system_name,
        modules,
        checked,
        focus: 0,
    }));
    state.pending_connect = None;
    state.status = None;
}

fn remote_form_submit(state: &mut RemoteNodesState, form: RemoteNodeForm) -> Option<Action> {
    match form {
        RemoteNodeForm::Connect(f) => {
            let host = match validate_remote_host(&f.host) {
                Ok(host) => host,
                Err(message) => {
                    state.set_status(message, true);
                    state.form = Some(RemoteNodeForm::Connect(f));
                    return Some(Action::Noop);
                }
            };
            let port = match parse_remote_port(&f.port) {
                Ok(port) => port,
                Err(message) => {
                    state.set_status(message, true);
                    state.form = Some(RemoteNodeForm::Connect(f));
                    return Some(Action::Noop);
                }
            };
            let name = f.name.trim().to_string();
            let action = Action::NodeConnect { host, port, name };
            state.form = None;
            state.set_status(remote_started_status(&action), false);
            Some(action)
        }
        RemoteNodeForm::Listen(f) => {
            let bind_addr = match validate_remote_host(&f.bind_addr) {
                Ok(bind_addr) => bind_addr,
                Err(message) => {
                    state.set_status(message, true);
                    state.form = Some(RemoteNodeForm::Listen(f));
                    return Some(Action::Noop);
                }
            };
            let port = match parse_remote_port(&f.port) {
                Ok(port) => port,
                Err(message) => {
                    state.set_status(message, true);
                    state.form = Some(RemoteNodeForm::Listen(f));
                    return Some(Action::Noop);
                }
            };
            let action = Action::NodeSetListen {
                node_id: f.node_id,
                bind_addr,
                port,
                enabled: f.enabled,
            };
            state.form = None;
            state.set_status(remote_started_status(&action), false);
            Some(action)
        }
        RemoteNodeForm::Checklist(c) => {
            let modules: Vec<String> = c
                .modules
                .iter()
                .zip(c.checked.iter())
                .filter(|(_, on)| **on)
                .map(|(name, _)| name.clone())
                .collect();
            if modules.is_empty() {
                state.set_status("Select at least one module", true);
                state.form = Some(RemoteNodeForm::Checklist(c));
                return Some(Action::Noop);
            }
            let action = Action::NodeAddModules {
                node_id: c.node_id,
                system_name: c.system_name,
                modules,
                start: true,
            };
            state.form = None;
            state.set_status(remote_started_status(&action), false);
            Some(action)
        }
    }
}

fn remote_nodes_form_key(
    state: &mut RemoteNodesState,
    key: crossterm::event::KeyEvent,
    hotkeys: &HotkeyConfig,
) -> Option<Action> {
    use crate::hotkeys::EditorAction;
    use crossterm::event::{KeyCode, KeyModifiers};
    let mut form = state.form.take()?;
    let editor_action = hotkeys.editor_action(&key);

    if form.edit_mode() {
        match editor_action {
            Some(EditorAction::SaveExit) => {
                form.set_edit_mode(false);
                state.form = Some(form);
                return Some(Action::Noop);
            }
            Some(EditorAction::Commit) => {
                form.set_edit_mode(false);
                state.form = Some(form);
                return Some(Action::Noop);
            }
            _ => {}
        }
        match key.code {
            KeyCode::Esc => {
                form.set_edit_mode(false);
            }
            KeyCode::Backspace => form.backspace(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                form.push_char(c);
            }
            _ => {}
        }
        state.form = Some(form);
        return Some(Action::Noop);
    }

    if key.code == KeyCode::Esc || editor_action == Some(EditorAction::SaveExit) {
        state.form = None;
        return Some(Action::Noop);
    }

    if key.code == KeyCode::Tab {
        let n = form.focus_count().max(1);
        form.set_focus((form.focus() + 1) % n);
        state.form = Some(form);
        return Some(Action::Noop);
    }
    if key.code == KeyCode::BackTab {
        let n = form.focus_count().max(1);
        form.set_focus((form.focus() + n - 1) % n);
        state.form = Some(form);
        return Some(Action::Noop);
    }

    match editor_action {
        Some(EditorAction::MoveDown) => {
            let n = form.focus_count().max(1);
            form.set_focus((form.focus() + 1) % n);
            state.form = Some(form);
            return Some(Action::Noop);
        }
        Some(EditorAction::MoveUp) => {
            let n = form.focus_count().max(1);
            form.set_focus((form.focus() + n - 1) % n);
            state.form = Some(form);
            return Some(Action::Noop);
        }
        Some(EditorAction::Commit) => {
            if form.is_text_focus() {
                form.set_edit_mode(true);
                state.form = Some(form);
                return Some(Action::Noop);
            }
            if form.is_toggle_focus() {
                form.toggle_focus();
                state.form = Some(form);
                return Some(Action::Noop);
            }
            let count = form.focus_count();
            let focus = form.focus();
            if focus + 2 == count {
                return remote_form_submit(state, form);
            }
            if focus + 1 == count {
                state.form = None;
                return Some(Action::Noop);
            }
            state.form = Some(form);
            return Some(Action::Noop);
        }
        _ => {}
    }

    if key.code == KeyCode::Char(' ') && form.is_toggle_focus() {
        form.toggle_focus();
        state.form = Some(form);
        return Some(Action::Noop);
    }
    // Existing module-manager forms accept direct typing on text fields; keep
    // that convenience alongside the config editor's Enter-to-edit mode. The
    // editor/navigation bindings above still win, so j/k/w/s move rows as the
    // config editor does.
    if form.is_text_focus() {
        match key.code {
            KeyCode::Backspace => form.backspace(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                form.push_char(c);
            }
            _ => {}
        }
    }
    state.form = Some(form);
    Some(Action::Noop)
}

fn remote_nodes_key(
    state: &mut RemoteNodesState,
    key: crossterm::event::KeyEvent,
    hotkeys: &HotkeyConfig,
) -> (Option<Action>, bool) {
    use crate::hotkeys::EditorAction;
    use crossterm::event::KeyCode;

    if state.form.is_some() {
        return (remote_nodes_form_key(state, key, hotkeys), false);
    }

    state.clamp_selection();
    let editor_action = hotkeys.editor_action(&key);
    if key.code == KeyCode::Esc || editor_action == Some(EditorAction::SaveExit) {
        return (Some(Action::Noop), true);
    }
    if key.code == KeyCode::Tab {
        state.action_focus = if state.action_focus.is_some() {
            None
        } else {
            Some(0)
        };
        return (Some(Action::Noop), false);
    }
    if key.code == KeyCode::BackTab {
        state.action_focus = None;
        return (Some(Action::Noop), false);
    }

    match editor_action {
        Some(EditorAction::MoveDown) => {
            let list_total = state.list_len();
            if let Some(ai) = state.action_focus {
                if ai + 1 < REMOTE_PANEL_ACTIONS.len() {
                    state.action_focus = Some(ai + 1);
                }
            } else if state.selected + 1 < list_total {
                state.selected += 1;
            } else {
                state.action_focus = Some(0);
            }
            (Some(Action::Noop), false)
        }
        Some(EditorAction::MoveUp) => {
            if let Some(ai) = state.action_focus {
                if ai > 0 {
                    state.action_focus = Some(ai - 1);
                } else {
                    state.action_focus = None;
                }
            } else {
                state.selected = state.selected.saturating_sub(1);
            }
            (Some(Action::Noop), false)
        }
        Some(EditorAction::Commit) => {
            let Some(ai) = state.action_focus else {
                return (Some(Action::Noop), false);
            };
            match REMOTE_PANEL_ACTIONS[ai] {
                RemotePanelAction::AddRemoteNode => {
                    state.form = Some(RemoteNodeForm::Connect(ConnectForm::default()));
                    state.status = None;
                    (Some(Action::Noop), false)
                }
                RemotePanelAction::Refresh => {
                    state.set_status("Refreshing nodes...", false);
                    (Some(Action::NodeRefresh), false)
                }
                RemotePanelAction::ApprovePending => {
                    let target = state
                        .selected_pending()
                        .map(|p| (p.node_id.clone(), p.display_name()));
                    match target {
                        Some((node_id, label)) if !node_id.trim().is_empty() => {
                            let action = Action::NodeApprove(node_id);
                            state.set_status(format!("Approving {label}..."), false);
                            (Some(action), false)
                        }
                        Some(_) => {
                            state.set_status("Node has no id to approve", true);
                            (Some(Action::Noop), false)
                        }
                        None => {
                            state.set_status("Select a pending node first", true);
                            (Some(Action::Noop), false)
                        }
                    }
                }
                RemotePanelAction::DenyPending => {
                    let target = state
                        .selected_pending()
                        .map(|p| (p.node_id.clone(), p.display_name()));
                    match target {
                        Some((node_id, label)) if !node_id.trim().is_empty() => {
                            let action = Action::NodeDeny(node_id);
                            state.set_status(format!("Denying {label}..."), false);
                            (Some(action), false)
                        }
                        Some(_) => {
                            state.set_status("Node has no id to deny", true);
                            (Some(Action::Noop), false)
                        }
                        None => {
                            state.set_status("Select a pending node first", true);
                            (Some(Action::Noop), false)
                        }
                    }
                }
                RemotePanelAction::SetListenPort => {
                    let target = state
                        .selected_node()
                        .map(|n| (n.node_id.clone(), n.display_name()));
                    match target {
                        Some((node_id, node_label)) => {
                            state.form = Some(RemoteNodeForm::Listen(ListenForm {
                                node_id,
                                node_label,
                                bind_addr: "0.0.0.0".to_string(),
                                port: String::new(),
                                enabled: true,
                                focus: 0,
                                edit_mode: false,
                            }));
                            state.status = None;
                            (Some(Action::Noop), false)
                        }
                        None => {
                            state.set_status("Select a node first", true);
                            (Some(Action::Noop), false)
                        }
                    }
                }
                RemotePanelAction::Close => (Some(Action::Noop), true),
            }
        }
        _ => (Some(Action::Noop), false),
    }
}

/// The visible slice of a long list, centred on `selected` and clamped to
/// `max` rows.
fn visible_range(len: usize, selected: usize, max: usize) -> (usize, usize) {
    if len <= max {
        return (0, len);
    }
    let mut start = selected.saturating_sub(max / 2);
    if start + max > len {
        start = len - max;
    }
    (start, start + max)
}

/// Draw the modules window's modal dialog centered over `area`: the `A`
/// autostart confirmation, the `C`/`R` cost/rank editors, or the `G`
/// permissions popup. A no-op when `dialog` is `None`.
/// Human-readable byte size (binary units).
fn human_bytes(n: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f32;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", n, UNITS[0])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

/// A duration in milliseconds as a compact human string (e.g. `3d 4h`).
fn human_duration_ms(ms: i64) -> String {
    if ms <= 0 {
        return "none".to_string();
    }
    let total_secs = (ms / 1000) as u64;
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    if days > 0 {
        format!("{}d {}h", days, hours)
    } else if hours > 0 {
        format!("{}h {}m", hours, mins)
    } else if mins > 0 {
        format!("{}m", mins)
    } else {
        format!("{}s", total_secs)
    }
}

/// An epoch-ms timestamp rendered as how long ago it was.
fn human_age_ms(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return "none".to_string();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let age = now.saturating_sub(ts_ms);
    if age <= 0 {
        "now".to_string()
    } else {
        format!("{} ago", human_duration_ms(age))
    }
}


fn remote_field_line(label: &str, value: &str, focused: bool, editing: bool) -> Line<'static> {
    let cursor = if focused { ">" } else { " " };
    let style = if focused {
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let suffix = if editing { "▏" } else { "" };
    Line::from(Span::styled(
        format!(" {cursor} {label:<28} {value}{suffix}"),
        style,
    ))
}

fn remote_bool_line(label: &str, value: bool, focused: bool) -> Line<'static> {
    remote_field_line(
        label,
        if value { "[x] yes" } else { "[ ] no" },
        focused,
        false,
    )
}

fn remote_action_line(label: &str, focused: bool) -> Line<'static> {
    let marker = if focused { "▸" } else { " " };
    let style = if focused {
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Cyan)
    };
    Line::from(Span::styled(format!(" {marker} {label}"), style))
}

fn remote_check_line(
    name: &str,
    alias: &str,
    checked: bool,
    focused: bool,
) -> Line<'static> {
    let marker = if focused { "▸" } else { " " };
    let base = if focused {
        Style::default()
            .fg(Color::White)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let check = if checked { "[x] yes" } else { "[ ] no" };
    Line::from(vec![
        Span::styled(format!(" {marker} "), Style::default().fg(Color::Cyan)),
        Span::styled(format!("{check:<8} "), base),
        Span::styled(format!("{name:<24} "), base),
        Span::styled(format!("→ {alias}"), Style::default().fg(Color::Gray)),
    ])
}

fn remote_node_row_line(
    node: &RemoteNodeInfo,
    selected: bool,
    pending_section: bool,
) -> Line<'static> {
    let (icon, status_label, status_color) = if pending_section || node.pending {
        ("◐", "pending", Color::Yellow)
    } else if node.online {
        ("●", "online", Color::Green)
    } else {
        ("○", "offline", Color::DarkGray)
    };
    let marker = if selected { "▸ " } else { "  " };
    let marker_style = if selected {
        Style::default()
            .fg(Color::Cyan)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let base = if selected {
        Style::default()
            .fg(Color::White)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let dim = if selected {
        base
    } else {
        Style::default().fg(Color::Gray)
    };
    let status_style = if selected {
        Style::default()
            .fg(status_color)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(status_color)
    };
    Line::from(vec![
        Span::styled(marker, marker_style),
        Span::styled(format!("{icon} {status_label:<7} "), status_style),
        Span::styled(format!("{:<16} ", node.display_name()), base),
        Span::styled(format!("{:<9} ", short_node_id(&node.node_id)), dim),
        Span::styled(format!("{:<20} ", node.display_address()), dim),
        Span::styled(format!("{:<18} ", node.placements_text()), dim),
        Span::styled(node.instances_text(), dim),
    ])
}

#[derive(Clone, Copy)]
enum RemoteDisplayLine {
    Node(usize),
    PendingHeader,
    Pending(usize),
}

fn render_remote_nodes(
    state: &mut RemoteNodesState,
    area: Rect,
    buf: &mut Buffer,
    colors: &ColorConfig,
) {
    let max_w = area.width.saturating_sub(2);
    if max_w < 20 || area.height < 6 {
        return;
    }
    let w = max_w.min(120);
    let h = area.height.saturating_sub(2).min(32);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let rect = Rect { x, y, width: w, height: h };
    ratatui::widgets::Clear.render(rect, buf);
    let block = Block::default()
        .title(" Remote Nodes ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(colors.active_border_color("modules")));
    let inner = rect.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });
    let bottom = inner.y + inner.height;
    let draw_line = |buf: &mut Buffer, y: u16, line: Line, inner: Rect| {
        if y < bottom {
            line.render(
                Rect {
                    x: inner.x,
                    y,
                    width: inner.width,
                    height: 1,
                },
                buf,
            );
        }
    };
    let dim = Style::default().fg(Color::DarkGray);

    if let Some(form) = state.form.as_ref() {
        let mut y = inner.y;
        draw_line(
            buf,
            y,
            Line::from(Span::styled(
                format!(" {}", form.title()),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            inner,
        );
        y = y.saturating_add(2);

        let actions_top = bottom.saturating_sub(4);
        match form {
            RemoteNodeForm::Connect(f) => {
                draw_line(
                    buf,
                    y,
                    remote_field_line("Host/IP", &f.host, f.focus == 0, f.edit_mode && f.focus == 0),
                    inner,
                );
                y = y.saturating_add(1);
                draw_line(
                    buf,
                    y,
                    remote_field_line("Port", &f.port, f.focus == 1, f.edit_mode && f.focus == 1),
                    inner,
                );
                y = y.saturating_add(1);
                draw_line(
                    buf,
                    y,
                    remote_field_line(
                        "Name (optional)",
                        &f.name,
                        f.focus == 2,
                        f.edit_mode && f.focus == 2,
                    ),
                    inner,
                );
            }
            RemoteNodeForm::Listen(f) => {
                draw_line(
                    buf,
                    y,
                    remote_field_line("Bind address", &f.bind_addr, f.focus == 0, f.edit_mode && f.focus == 0),
                    inner,
                );
                y = y.saturating_add(1);
                draw_line(
                    buf,
                    y,
                    remote_field_line("Port", &f.port, f.focus == 1, f.edit_mode && f.focus == 1),
                    inner,
                );
                y = y.saturating_add(1);
                draw_line(
                    buf,
                    y,
                    remote_bool_line("Enabled", f.enabled, f.focus == 2),
                    inner,
                );
            }
            RemoteNodeForm::Checklist(f) => {
                draw_line(
                    buf,
                    y,
                    Line::from(Span::styled(
                        " Modules discovered by the node (Space toggles):",
                        dim,
                    )),
                    inner,
                );
                y = y.saturating_add(1);
                let content_end = actions_top;
                let rows = content_end.saturating_sub(y) as usize;
                if f.modules.is_empty() {
                    draw_line(
                        buf,
                        y,
                        Line::from(Span::styled(
                            " (no modules discovered)",
                            Style::default().fg(Color::Gray),
                        )),
                        inner,
                    );
                } else {
                    let scroll_focus = f.focus.min(f.modules.len() - 1);
                    let (start, end) = visible_range(f.modules.len(), scroll_focus, rows.max(1));
                    for (row, idx) in (y..).zip(start..end) {
                        if row >= content_end {
                            break;
                        }
                        let alias = format!("{}-{}", f.system_name, f.modules[idx]);
                        let line = remote_check_line(
                            &f.modules[idx],
                            &alias,
                            f.checked.get(idx).copied().unwrap_or(false),
                            f.focus == idx,
                        );
                        draw_line(buf, row, line, inner);
                    }
                }
            }
        }

        // Confirm / Cancel are selectable rows at the bottom of every form.
        let count = form.focus_count();
        let confirm_focus = count.saturating_sub(2);
        let cancel_focus = count.saturating_sub(1);
        let focus = form.focus();
        let confirm_label = match form {
            RemoteNodeForm::Connect(_) => "[Confirm] Connect",
            RemoteNodeForm::Listen(_) => "[Confirm] Save",
            RemoteNodeForm::Checklist(_) => "[Confirm] Add Selected Modules",
        };
        draw_line(
            buf,
            actions_top,
            remote_action_line(confirm_label, focus == confirm_focus),
            inner,
        );
        draw_line(
            buf,
            actions_top.saturating_add(1),
            remote_action_line("[Cancel]", focus == cancel_focus),
            inner,
        );

        if let Some(status) = &state.status {
            draw_line(
                buf,
                bottom.saturating_sub(2),
                Line::from(Span::styled(
                    format!(" {}", status.text),
                    Style::default().fg(if status.error { Color::Red } else { Color::Yellow }),
                )),
                inner,
            );
        }
        let hint = if form.edit_mode() {
            " Enter finish · Esc stop "
        } else if matches!(form, RemoteNodeForm::Checklist(_)) {
            " ↑/↓ or j/k move · Space toggle · Enter activate · Esc cancel "
        } else {
            " ↑/↓ or j/k move · Enter edit/activate · Esc cancel "
        };
        draw_line(
            buf,
            bottom.saturating_sub(1),
            Line::from(Span::styled(hint, dim)),
            inner,
        );
        block.render(rect, buf);
        return;
    }

    state.clamp_selection();
    let list_top = inner.y.saturating_add(1);
    let actions_h = REMOTE_PANEL_ACTIONS.len() as u16 + 1;
    let actions_top = bottom.saturating_sub(2 + actions_h);
    let list_h = actions_top.saturating_sub(list_top) as usize;
    let mut display_lines: Vec<RemoteDisplayLine> = Vec::new();
    for idx in 0..state.nodes.len() {
        display_lines.push(RemoteDisplayLine::Node(idx));
    }
    if !state.pending.is_empty() {
        display_lines.push(RemoteDisplayLine::PendingHeader);
        for idx in 0..state.pending.len() {
            display_lines.push(RemoteDisplayLine::Pending(idx));
        }
    }
    let selected_line = if state.selected < state.nodes.len() {
        state.selected
    } else if !state.pending.is_empty() {
        state.nodes.len() + 1 + (state.selected.saturating_sub(state.nodes.len()))
    } else {
        0
    };
    let (start, end) = visible_range(display_lines.len(), selected_line, list_h.max(1));
    state.scroll = start;

    draw_line(
        buf,
        inner.y,
        Line::from(Span::styled(
            "  ST STATUS    NAME             NODE ID    ADDRESS              PLACEMENTS         INSTANCES",
            dim.add_modifier(Modifier::BOLD),
        )),
        inner,
    );

    if display_lines.is_empty() {
        let text = if state.loaded {
            " No remote nodes configured. Choose [Add Remote Node] below."
        } else {
            " Loading nodes..."
        };
        draw_line(
            buf,
            list_top,
            Line::from(Span::styled(text, Style::default().fg(Color::Gray))),
            inner,
        );
    } else {
        for (row, line_idx) in (list_top..).zip(start..end) {
            if row >= actions_top {
                break;
            }
            let line = match display_lines[line_idx] {
                RemoteDisplayLine::Node(idx) => {
                    let node = &state.nodes[idx];
                    remote_node_row_line(node, idx == state.selected, false)
                }
                RemoteDisplayLine::PendingHeader => Line::from(Span::styled(
                    "  [PENDING APPROVAL]",
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )),
                RemoteDisplayLine::Pending(idx) => {
                    let combined = state.nodes.len() + idx;
                    let node = &state.pending[idx];
                    remote_node_row_line(node, combined == state.selected, true)
                }
            };
            draw_line(buf, row, line, inner);
        }
    }

    draw_line(
        buf,
        actions_top,
        Line::from(Span::styled(
            " ACTIONS",
            dim.add_modifier(Modifier::BOLD),
        )),
        inner,
    );
    for (i, action) in REMOTE_PANEL_ACTIONS.iter().enumerate() {
        let row = actions_top.saturating_add(1 + i as u16);
        draw_line(
            buf,
            row,
            remote_action_line(action.label(), state.action_focus == Some(i)),
            inner,
        );
    }

    if let Some(status) = &state.status {
        draw_line(
            buf,
            bottom.saturating_sub(2),
            Line::from(Span::styled(
                format!(" {}", status.text),
                Style::default().fg(if status.error { Color::Red } else { Color::Yellow }),
            )),
            inner,
        );
    }
    draw_line(
        buf,
        bottom.saturating_sub(1),
        Line::from(Span::styled(
            " ↑/↓ or j/k move · Tab actions · Enter activate · Esc close ",
            dim,
        )),
        inner,
    );
    block.render(rect, buf);
}

fn render_dialog(
    dialog: &mut Option<ModuleDialog>,
    area: Rect,
    buf: &mut Buffer,
    colors: &ColorConfig,
    stats: &GlobalStats,
) {
    if let Some(ModuleDialog::RemoteNodes(state)) = dialog.as_mut() {
        // RemoteNodes is interactive (scroll + multi-field forms), so it draws
        // itself instead of going through the fixed line list below.
        render_remote_nodes(state, area, buf, colors);
        return;
    }
    let Some(dialog) = dialog.as_ref() else { return };
    let bold = Style::default().fg(Color::White).add_modifier(Modifier::BOLD);
    let (title, lines): (&str, Vec<(String, Style)>) = match dialog {
        ModuleDialog::AddMenu { selected } => {
            let opt = |idx: usize, text: &str| {
                let style = if *selected == idx {
                    Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                (format!(" {} {}", if *selected == idx { ">" } else { " " }, text), style)
            };
            (
                " add ",
                vec![
                    (" Add a new module or connect a remote node".to_string(), bold),
                    (String::new(), Style::default()),
                    opt(0, "Local module   (add-module folder browser)"),
                    opt(1, "Remote node    (Remote Nodes panel)"),
                    (String::new(), Style::default()),
                    (
                        " w/s or ↑/↓ select   Enter choose   Esc close".to_string(),
                        Style::default().fg(Color::DarkGray),
                    ),
                ],
            )
        }
        ModuleDialog::Autostart { module, enable } => (
            " autostart ",
            vec![
                (
                    format!(
                        " {} autostart for {}?",
                        if *enable { "Enable" } else { "Disable" },
                        module
                    ),
                    bold,
                ),
                (String::new(), Style::default()),
                (
                    " Autostart modules launch when the engine starts.".to_string(),
                    Style::default().fg(Color::Gray),
                ),
                (String::new(), Style::default()),
                (
                    " [y] yes    [n/esc] no".to_string(),
                    Style::default().fg(Color::Cyan),
                ),
            ],
        ),
        ModuleDialog::LiveOnly { module, enable } => (
            " live only ",
            vec![
                (
                    format!(
                        " {} live only for {}?",
                        if *enable { "Enable" } else { "Disable" },
                        module
                    ),
                    bold,
                ),
                (String::new(), Style::default()),
                (
                    " Live-only modules start automatically only while a stream is live.".to_string(),
                    Style::default().fg(Color::Gray),
                ),
                (String::new(), Style::default()),
                (
                    " [y] yes    [n/esc] no".to_string(),
                    Style::default().fg(Color::Cyan),
                ),
            ],
        ),
        ModuleDialog::Price { module, input } => (
            " cost ",
            vec![
                (format!(" Cost (points) for {module}:"), bold),
                (String::new(), Style::default()),
                (format!(" > {input}"), Style::default().fg(Color::White)),
                (String::new(), Style::default()),
                (
                    " Enter to save   esc to cancel   (empty = free)".to_string(),
                    Style::default().fg(Color::DarkGray),
                ),
            ],
        ),
        ModuleDialog::Rank { module, input } => (
            " rank ",
            vec![
                (format!(" Minimum rank (0-1) for {module}:"), bold),
                (String::new(), Style::default()),
                (format!(" > {input}"), Style::default().fg(Color::White)),
                (String::new(), Style::default()),
                (
                    " Enter to save   esc to cancel   (0 = no gate)".to_string(),
                    Style::default().fg(Color::DarkGray),
                ),
            ],
        ),
        ModuleDialog::Authority {
            module,
            tiers,
            selected,
        } => {
            let mut lines = vec![
                (format!(" Authority for {module}:"), bold),
                (String::new(), Style::default()),
            ];
            for (idx, tier) in tiers.iter().enumerate() {
                let cursor = if idx == *selected { ">" } else { " " };
                let style = if idx == *selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push((
                    format!(" {cursor} {:<10} ({})", tier.name, tier.value),
                    style,
                ));
            }
            lines.push((String::new(), Style::default()));
            lines.push((
                " Enter to save   esc to cancel   j/k/w/s to move".to_string(),
                Style::default().fg(Color::DarkGray),
            ));
            (" permissions ", lines)
        }
        ModuleDialog::Profiles {
            profiles,
            active,
            selected,
            ..
        } => {
            let mut lines = vec![
                (format!(" Active profile: {active}"), bold),
                (String::new(), Style::default()),
            ];
            if profiles.is_empty() {
                lines.push((
                    " No profiles reported yet.".to_string(),
                    Style::default().fg(Color::Gray),
                ));
            }
            let (start, end) = visible_range(profiles.len(), *selected, 10);
            for (idx, profile) in profiles.iter().enumerate().take(end).skip(start) {
                let cursor = if idx == *selected { ">" } else { " " };
                let marker = if profile.name == *active { "*" } else { " " };
                let kind = if profile.reserved { "reserved" } else { "custom" };
                let abbr: String = if profile.abbr.is_empty() {
                    profile.name.chars().take(3).collect()
                } else {
                    profile.abbr.clone()
                };
                let style = if idx == *selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(
                        parse_hex_color(&profile.color).unwrap_or(Color::White),
                    )
                };
                lines.push((
                    format!(
                        " {cursor} {marker} {:<18} {:<4} {:<9} [{kind}] {} mod(s)",
                        profile.name,
                        abbr,
                        profile.color,
                        profile.modules.len()
                    ),
                    style,
                ));
            }
            lines.push((String::new(), Style::default()));
            lines.push((
                " j/k select  enter activate (reserved=auto)  m members  n new  s style  r rename  d delete  a activate  esc close"
                    .to_string(),
                Style::default().fg(Color::DarkGray),
            ));
            (" profiles ", lines)
        }
        ModuleDialog::ProfileName { mode, input, .. } => {
            let prompt = match mode {
                ProfileNameMode::Create => " New profile name:".to_string(),
                ProfileNameMode::Rename(from) => format!(" Rename {from} to:"),
            };
            (
                " profile name ",
                vec![
                    (prompt, bold),
                    (String::new(), Style::default()),
                    (format!(" > {input}"), Style::default().fg(Color::White)),
                    (String::new(), Style::default()),
                    (
                        " Enter to save   esc to cancel".to_string(),
                        Style::default().fg(Color::DarkGray),
                    ),
                ],
            )
        }
        ModuleDialog::ProfileStyle {
            profile,
            abbr,
            color,
            focus,
            create,
            ..
        } => {
            let title = if *create {
                format!(" New profile {profile}:")
            } else {
                format!(" Style for {profile}:")
            };
            let field = |label: &str, value: &str, focused: bool| {
                let cursor = if focused { ">" } else { " " };
                (
                    format!(" {cursor} {label:<6} {value}"),
                    if focused {
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::White)
                    },
                )
            };
            let mut lines = vec![
                (title, bold),
                (String::new(), Style::default()),
                field("abbr", abbr, *focus == 0),
                field("color", color, *focus == 1),
            ];
            if let Some(swatch) = parse_hex_color(color) {
                lines.push((
                    format!("   preview {color}"),
                    Style::default().fg(swatch),
                ));
            }
            lines.push((String::new(), Style::default()));
            lines.push((
                " tab switch   enter save   esc cancel".to_string(),
                Style::default().fg(Color::DarkGray),
            ));
            (" profile style ", lines)
        }
        ModuleDialog::ProfileDelete { profile, .. } => (
            " delete profile ",
            vec![
                (format!(" Delete profile {profile}?"), bold),
                (String::new(), Style::default()),
                (
                    " Its module membership is discarded.".to_string(),
                    Style::default().fg(Color::Gray),
                ),
                (String::new(), Style::default()),
                (
                    " [y] delete    [n/esc] cancel".to_string(),
                    Style::default().fg(Color::Cyan),
                ),
            ],
        ),
        ModuleDialog::ProfileMembership {
            profile,
            module_names,
            checked,
            selected,
            ..
        } => {
            let mut lines = vec![
                (format!(" Membership for {profile}:"), bold),
                (String::new(), Style::default()),
            ];
            if module_names.is_empty() {
                lines.push((
                    " No modules discovered.".to_string(),
                    Style::default().fg(Color::Gray),
                ));
            }
            let (start, end) = visible_range(module_names.len(), *selected, 12);
            for (idx, name) in module_names.iter().enumerate().take(end).skip(start) {
                let cursor = if idx == *selected { ">" } else { " " };
                let mark = if checked.get(idx).copied().unwrap_or(false) {
                    "x"
                } else {
                    " "
                };
                let style = if idx == *selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push((format!(" {cursor} [{mark}] {name}"), style));
            }
            lines.push((String::new(), Style::default()));
            lines.push((
                " Space toggle   enter save   esc cancel".to_string(),
                Style::default().fg(Color::DarkGray),
            ));
            (" profile members ", lines)
        }
        ModuleDialog::Database { days_input, confirm } => {
            let mut lines = vec![(String::new(), Style::default())];
            if !stats.db_info_seen {
                lines.push((
                    " Loading database info...".to_string(),
                    Style::default().fg(Color::Gray),
                ));
            } else if stats.db_targets.is_empty() {
                lines.push((
                    " No database targets reported.".to_string(),
                    Style::default().fg(Color::Gray),
                ));
            }
            for target in &stats.db_targets {
                let exists = if target.exists { "exists" } else { "missing" };
                lines.push((
                    format!(
                        " {:<9} {:<8} {:>9}  {}",
                        target.label,
                        exists,
                        human_bytes(target.size_bytes),
                        target.path
                    ),
                    Style::default().fg(if target.exists { Color::White } else { Color::Red }),
                ));
                if let Some(detail) = &target.detail {
                    lines.push((
                        format!(
                            "           samples {}  metrics {}  oldest {}  newest {}  retention {}",
                            detail.samples,
                            detail.metrics,
                            human_age_ms(detail.oldest_ms),
                            human_age_ms(detail.newest_ms),
                            human_duration_ms(detail.retention_ms),
                        ),
                        Style::default().fg(Color::DarkGray),
                    ));
                }
            }
            lines.push((String::new(), Style::default()));
            lines.push((
                format!(" stats cleanup: older than [{}] days", days_input),
                bold,
            ));
            if let Some(preview) = &stats.db_preview {
                lines.push((
                    format!(
                        " preview: {} sample(s) older than {} day(s)",
                        preview.count, preview.older_than_days
                    ),
                    Style::default().fg(Color::Yellow),
                ));
            } else {
                lines.push((
                    " p preview   (timeline/archive are inspect-only)".to_string(),
                    Style::default().fg(Color::Gray),
                ));
            }
            if *confirm {
                lines.push((
                    " DELETE those samples now?  [y] confirm   [n/esc] cancel".to_string(),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            }
            lines.push((String::new(), Style::default()));
            lines.push((
                " 0-9 edit days  backspace  p preview  e execute  r refresh  esc close".to_string(),
                Style::default().fg(Color::DarkGray),
            ));
            (" database manager ", lines)
        }
        ModuleDialog::Notice { message } => (
            " notice ",
            vec![
                (message.clone(), bold),
                (String::new(), Style::default()),
                (
                    " press any key / esc to dismiss".to_string(),
                    Style::default().fg(Color::DarkGray),
                ),
            ],
        ),
        ModuleDialog::RemoteNodes(_) => (" remote nodes ", Vec::new()),
    };

    let w = 66u16.min(area.width.saturating_sub(2)).max(24);
    let h = (lines.len() as u16 + 2).min(area.height.saturating_sub(2)).max(3);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let rect = Rect { x, y, width: w, height: h };

    // Clear the region first so the list does not show through the dialog.
    ratatui::widgets::Clear.render(rect, buf);

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(colors.active_border_color("modules")));
    let inner = rect.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });

    for (i, (text, style)) in lines.iter().enumerate() {
        if (i as u16) >= inner.height {
            break;
        }
        Line::from(Span::styled(text.clone(), *style)).render(
            Rect {
                x: inner.x,
                y: inner.y + i as u16,
                width: inner.width,
                height: 1,
            },
            buf,
        );
    }
    block.render(rect, buf);
}

/// How a file/folder in the add-module browser should be presented. Drives the
/// row colour only — selection is by path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    /// The `../` row at the top (go up one directory).
    Parent,
    /// A `cockatiel_module_info.json` file — the thing the operator is looking
    /// for. Rendered green.
    Manifest,
    /// A directory that contains a manifest within one level. Rendered yellow.
    ModuleFolder,
    /// Anything else. Rendered light gray.
    Other,
}

/// One row in the add-module folder browser.
#[derive(Debug, Clone)]
pub struct BrowserEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub kind: BrowserKind,
}

/// A module the operator has selected in the browser, awaiting confirmation.
#[derive(Debug, Clone)]
pub struct PendingAdopt {
    /// The module directory (the manifest's parent).
    pub module_dir: PathBuf,
    /// The manifest's declared module name.
    pub module_name: String,
    /// The folder lives outside the standard modules directory.
    pub outside: bool,
    /// The module name is already present in `modules.json`.
    pub already_known: bool,
}

/// The add-module folder browser state. A single `cwd` with its entries; the
/// `../` row is always first. `confirm` is step 1 (add?); `relink` is step 2
/// (move/link, only when the folder is outside the standard directory).
#[derive(Debug, Clone)]
pub struct ModuleBrowser {
    pub cwd: PathBuf,
    pub entries: Vec<BrowserEntry>,
    pub selected: usize,
    pub scroll: usize,
    pub confirm: Option<PendingAdopt>,
    pub relink: Option<PendingAdopt>,
}

/// One step in a config path (a map key or an array index).
#[derive(Debug, Clone, PartialEq)]
enum Seg {
    Key(String),
    Idx(usize),
}

/// What a row is: a leaf value, a "+" row that appends to a map/list, or a
/// non-editable group label (an object/array's key).
#[derive(Debug, Clone, PartialEq)]
enum RowKind {
    Scalar,
    AddMap,
    AddList,
    Group,
}

/// The JSON type a scalar row was loaded as.
///
/// Validation is driven by what the value WAS, not by re-guessing it from the
/// text: a loaded number that the operator turns into "abc" must be refused as
/// "not a valid number", even though "abc" would re-encode as a string. Only
/// JSON rows carry a real kind; `.env` values and structural rows are `Str`
/// (free-form).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueKind {
    Str,
    Number,
    Bool,
}

/// One editable/structural row in the config editor.
#[derive(Debug, Clone)]
struct EditorRow {
    /// "env" or "json".
    source: String,
    /// Location in the tree (map keys + array indices).
    path: Vec<Seg>,
    /// Scalar value, or the pending input for a "+" row.
    value: String,
    cursor: usize,
    /// `.env` rows are secrets — censored on screen.
    is_secret: bool,
    kind: RowKind,
    /// The type the value was loaded as, used to validate an edit. See
    /// [`ValueKind`].
    orig_kind: ValueKind,
    /// Parent display label for "+" rows (used to name new children).
    add_base: String,
    /// The value this row was LOADED with, so a save can tell an actual edit
    /// from a re-write of what was already on disk. Empty for a row a "+"
    /// commit just created (it never existed on disk), which is what makes a
    /// newly added setting count as a change.
    original: String,
}

/// Which files the open config editor is pointed at. The engine owns a
/// `.env` + `config.json` like any module but is not a plugin, so the post-save
/// restart warning is decided by the TARGET rather than by looking the name up
/// in the module list (where it would never be found).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorTarget {
    Engine,
    Module,
    UserDb,
    Tui,
}

/// The config editor: a tree of the target's `.env` + `config.json` flattened
/// into editable rows, with "+" rows to add keys (maps) / items (arrays).
#[derive(Debug, Clone)]
struct ConfigEditor {
    target: EditorTarget,
    /// Shown in the editor's title bar; a module name, or `ENGINE_ROW_LABEL`.
    label: String,
    /// Destination for saves. For modules this is the writable data dir; the
    /// install dir is only ever read from.
    dir: PathBuf,
    rows: Vec<EditorRow>,
    selected: usize,
    /// Scroll offset in DISPLAY LINES (see [`EditorLine`]), not row indices.
    scroll: usize,
    /// Set after Esc is pressed: await y/n before saving (or discarding).
    confirm_save: bool,
    /// True while the selected row's value is being typed into. In nav mode
    /// (`false`) j/k/arrows move and Enter starts editing; in edit mode the
    /// keys are handled literally so j/k/Enter can be typed.
    edit_mode: bool,
}

/// How many lines of context the editor keeps between the cursor and the top or
/// bottom edge before it scrolls.
const SCROLL_MARGIN: usize = 3;

/// One rendered line of the config editor.
///
/// Rows and the chrome around them are tracked explicitly because they are not
/// 1:1: a section header consumes a line without being an editable row, and
/// every row is followed by a blank continuation line. Scrolling used to treat
/// one row as one line, so the viewport was ~2x too small and the selected row
/// fell off the bottom of the window without the view ever following it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EditorLine {
    /// The `.env` / `config.json` section banner.
    Header { source: String },
    /// An editable row.
    Row { index: usize, prefix: String },
    /// A continuation line of a multi-line value (line 1..N of the value, under
    /// the row's first line). The row's own `Row` line is line 0.
    RowCont { index: usize, prefix: String },
    /// The blank continuation line drawn under a row.
    Blank { prefix: String },
}

/// The number of display lines a row's value occupies (1 for a single-line
/// value, or for a value that is not rendered as a multi-line scalar).
fn row_value_line_count(row: &EditorRow) -> usize {
    if row.kind == RowKind::Scalar && !row.is_secret && row.value.contains('\n') {
        row.value.split('\n').count()
    } else {
        1
    }
}

/// The full ordered list of display lines for `rows`.
///
/// Pure and independent of the window size so the scroll arithmetic can be
/// tested without rendering anything.
fn editor_lines(rows: &[EditorRow]) -> Vec<EditorLine> {
    let mut out: Vec<EditorLine> = Vec::new();
    let mut prev: Option<String> = None;
    for (i, row) in rows.iter().enumerate() {
        if prev.as_deref() != Some(row.source.as_str()) {
            out.push(EditorLine::Header {
                source: row.source.clone(),
            });
            prev = Some(row.source.clone());
        }
        // "+" rows hang one level under their parent; groups/scalars sit at
        // their own depth.
        let depth = if matches!(row.kind, RowKind::AddMap | RowKind::AddList) {
            row.path.len() + 1
        } else {
            row.path.len()
        };
        let prefix = ModulesWindow::tree_prefix(rows, i, depth);
        out.push(EditorLine::Row {
            index: i,
            prefix: prefix.clone(),
        });
        // A visible, non-masked scalar with newlines gets one continuation
        // display line per extra value line, so the tree grows to fit it.
        for _ in 1..row_value_line_count(row) {
            out.push(EditorLine::RowCont {
                index: i,
                prefix: prefix.clone(),
            });
        }
        if i + 1 < rows.len() {
            out.push(EditorLine::Blank { prefix });
        }
    }
    out
}

/// `(line, column)` of a cursor char-index within a value, counted in CHARS
/// (not bytes) so multi-byte text and newlines behave.
fn cursor_line_col(value: &str, cursor: usize) -> (usize, usize) {
    let mut line = 0usize;
    let mut col = 0usize;
    for (i, ch) in value.chars().enumerate() {
        if i == cursor {
            return (line, col);
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// Move a cursor char-index up/down within a multi-line value, keeping the
/// column where it fits on the target line. A no-op when there is no line in
/// that direction (which is the whole of the single-line behaviour).
fn cursor_move_vertical(value: &str, cursor: usize, delta: isize) -> usize {
    let lines: Vec<&str> = value.split('\n').collect();
    let (line, col) = cursor_line_col(value, cursor);
    let target = line as isize + delta;
    if target < 0 || target as usize >= lines.len() {
        return cursor;
    }
    let target = target as usize;
    let mut idx = 0usize;
    for l in &lines[..target] {
        idx += l.chars().count() + 1; // +1 for the newline between lines.
    }
    idx + col.min(lines[target].chars().count())
}

/// The [`ValueKind`] a JSON scalar was loaded as. Anything that is not a
/// string/number/bool (null, an object, an array) is treated as a free-form
/// string, since there is no literal to validate against.
fn value_kind(v: &serde_json::Value) -> ValueKind {
    match v {
        serde_json::Value::Number(_) => ValueKind::Number,
        serde_json::Value::Bool(_) => ValueKind::Bool,
        _ => ValueKind::Str,
    }
}

/// The reason a **Scalar** row cannot be saved, or `None` when it is fine.
///
/// Only scalars are validated: groups and "+" rows do not hold a saved value
/// yet. The rules follow what the save path can actually represent — an empty
/// map key has nowhere to go, `.env` is line-oriented (a newline would split
/// one setting into two), and a JSON number/bool has to re-encode as the type
/// it was loaded as (see [`ValueKind`]). A JSON string is always valid.
fn row_validation_error(row: &EditorRow) -> Option<String> {
    if row.kind != RowKind::Scalar {
        return None;
    }
    if let Some(Seg::Key(k)) = row.path.last() {
        if k.trim().is_empty() {
            return Some("empty key".to_string());
        }
    }
    if row.source == "env" && row.value.contains('\n') {
        return Some("a newline can't be stored in .env".to_string());
    }
    if row.source == "json" {
        match row.orig_kind {
            ValueKind::Number => {
                if row.value.contains('\n') {
                    return Some("a newline isn't valid in a number".to_string());
                }
                if row.value.trim().parse::<f32>().is_err() {
                    return Some("not a valid number".to_string());
                }
            }
            ValueKind::Bool => {
                if row.value.contains('\n') {
                    return Some("a newline isn't valid in a boolean".to_string());
                }
                let t = row.value.trim();
                if t != "true" && t != "false" {
                    return Some("not a valid boolean (true/false)".to_string());
                }
            }
            ValueKind::Str => {}
        }
    }
    None
}

/// Every invalid scalar row as `(row index, message)`. Drives both the red
/// highlight while editing and the save-time warning.
fn invalid_rows(rows: &[EditorRow]) -> Vec<(usize, String)> {
    rows.iter()
        .enumerate()
        .filter_map(|(i, r)| row_validation_error(r).map(|e| (i, e)))
        .collect()
}

/// A human path label for a row, e.g. `inputs[2].port`.
fn path_display(path: &[Seg]) -> String {
    let mut s = String::new();
    for seg in path {
        match seg {
            Seg::Key(k) => {
                if !s.is_empty() {
                    s.push('.');
                }
                s.push_str(k);
            }
            Seg::Idx(i) => s.push_str(&format!("[{}]", i)),
        }
    }
    s
}

/// A one-line summary of every invalid row, for the save-confirmation banner,
/// or `None` when nothing is wrong. The list is capped so the banner stays one
/// line; the count is always exact.
fn invalid_summary(rows: &[EditorRow]) -> Option<String> {
    let invalid = invalid_rows(rows);
    if invalid.is_empty() {
        return None;
    }
    const CAP: usize = 4;
    let mut parts: Vec<String> = invalid
        .iter()
        .take(CAP)
        .map(|(i, e)| format!("\"{}\" {}", path_display(&rows[*i].path), e))
        .collect();
    if invalid.len() > CAP {
        parts.push(format!("and {} more", invalid.len() - CAP));
    }
    Some(format!(
        "{} invalid value(s): {}",
        invalid.len(),
        parts.join("; ")
    ))
}

/// The display-line index of the selected row.
fn editor_selected_line(lines: &[EditorLine], selected: usize) -> usize {
    lines
        .iter()
        .position(|l| matches!(l, EditorLine::Row { index, .. } if *index == selected))
        .unwrap_or(0)
}

/// The scroll offset that keeps `line` visible inside a `visible`-line viewport
/// with at least `margin` lines of context above and below it.
///
/// Scrolling only kicks in once the cursor comes within `margin` of an edge, so
/// moving one row at a time does not shuffle the view; by the time it does, the
/// cursor has been pushed to the 3rd line from the relevant edge. The margin is
/// halved on short viewports so the two constraints can never cross and push the
/// cursor off screen, and the result is pulled back so the view never scrolls
/// past the end of the content.
fn editor_scroll_for(
    line: usize,
    scroll: usize,
    visible: usize,
    margin: usize,
    total: usize,
) -> usize {
    if visible == 0 {
        return 0;
    }
    let margin = margin.min(visible.saturating_sub(1) / 2);
    // Cursor must sit >= margin from the top:  scroll <= line - margin
    let upper = line.saturating_sub(margin);
    // ...and >= margin from the bottom:            scroll >= line + margin + 1 - visible
    let lower = (line + margin + 1).saturating_sub(visible);
    let mut s = if scroll > upper {
        upper
    } else if scroll < lower {
        lower
    } else {
        scroll
    };
    // Don't scroll past the end. The bottom margin is only a preference — near
    // the end of the content it is unsatisfiable, and overshooting instead
    // would leave blank rows under the last one, so settle for the cursor
    // sitting lower in the viewport as long as it is still visible.
    let max_scroll = total.saturating_sub(visible);
    if s > max_scroll && line >= max_scroll {
        s = max_scroll;
    }
    s
}

impl ModulesWindow {
    pub fn new() -> Self {
        Self {
            scroll: 0,
            // Land on the ENGINE row, not the `[ENGINE]` header above it: the
            // header merely names the group, while the engine row is where the
            // engine's own actions (and its config editor) live.
            selected: ENGINE_ROW,
            link_rect: None,
            link_url: None,
            editing: None,
            last_saved_module: None,
            last_saved_engine: None,
            browser: None,
            dialog: None,
            column_selected: Some(Column::Module),
            collapsed: HashSet::new(),
            column_widths: HashMap::new(),
            column_order: Column::fixed_all(),
            dragging_column: None,
            last_columns: None,
            header_rect: None,
        }
    }

    /// Re-encode an edited value back to a `config.json` value, preserving the
    /// type: numbers/bools → native, everything else → string.
    fn json_value(text: &str, is_list: bool) -> serde_json::Value {
        if is_list {
            let items: Vec<String> = text
                .split('\n')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            return serde_json::Value::Array(items.into_iter().map(serde_json::Value::String).collect());
        }
        let t = text.trim();
        if let Ok(n) = t.parse::<i32>() {
            serde_json::Value::Number(n.into())
        } else if let Ok(f) = t.parse::<f32>() {
            serde_json::Number::from_f64(f as f64)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|| serde_json::Value::String(t.to_string()))
        } else if t == "true" {
            serde_json::Value::Bool(true)
        } else if t == "false" {
            serde_json::Value::Bool(false)
        } else {
            serde_json::Value::String(t.to_string())
        }
    }

    /// A scalar value as its JSON string form.
    fn scalar_text(v: &serde_json::Value) -> String {
        match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            _ => String::new(),
        }
    }

    /// Flatten a JSON value into rows (recursively), appending "+" rows after
    /// every map and list.
    fn flatten_value(out: &mut Vec<EditorRow>, source: &str, path: Vec<Seg>, display: String, v: &serde_json::Value) {
        match v {
            serde_json::Value::Object(map) => {
                if !path.is_empty() {
                    out.push(EditorRow {
                        source: source.to_string(),
                        path: path.clone(),
                        value: String::new(),
                        cursor: 0,
                        is_secret: false,
                        kind: RowKind::Group,
                        orig_kind: ValueKind::Str,
                        add_base: String::new(),
                        original: String::new(),
                    });
                }
                for (k, val) in map {
                    let mut p = path.clone();
                    p.push(Seg::Key(k.clone()));
                    let d = if display.is_empty() { k.clone() } else { format!("{}.{}", display, k) };
                    Self::flatten_value(out, source, p, d, val);
                }
                out.push(EditorRow {
                    source: source.to_string(),
                    path,
                    value: String::new(),
                    cursor: 0,
                    is_secret: false,
                    kind: RowKind::AddMap,
                    orig_kind: ValueKind::Str,
                    add_base: display.clone(),
                    original: String::new(),
                });
            }
            serde_json::Value::Array(arr) => {
                if !path.is_empty() {
                    out.push(EditorRow {
                        source: source.to_string(),
                        path: path.clone(),
                        value: String::new(),
                        cursor: 0,
                        is_secret: false,
                        kind: RowKind::Group,
                        orig_kind: ValueKind::Str,
                        add_base: String::new(),
                        original: String::new(),
                    });
                }
                for (i, val) in arr.iter().enumerate() {
                    let mut p = path.clone();
                    p.push(Seg::Idx(i));
                    let d = format!("{}[{}]", display, i);
                    Self::flatten_value(out, source, p, d, val);
                }
                out.push(EditorRow {
                    source: source.to_string(),
                    path,
                    value: String::new(),
                    cursor: 0,
                    is_secret: false,
                    kind: RowKind::AddList,
                    orig_kind: ValueKind::Str,
                    add_base: display.clone(),
                    original: String::new(),
                });
            }
            other => {
                let value = Self::scalar_text(other);
                out.push(EditorRow {
                    source: source.to_string(),
                    path,
                    value: value.clone(),
                    cursor: value.chars().count(),
                    is_secret: false,
                    kind: RowKind::Scalar,
                    orig_kind: value_kind(other),
                    add_base: String::new(),
                    original: value.clone(),
                });
            }
        }
    }

    /// Load a module's `.env` + `config.json` into a flat, editable row list.
    fn load_rows(module_name: &str, dir: &std::path::Path) -> Vec<EditorRow> {
        Self::load_rows_from(&dir.join(".env"), &dir.join("config.json"), module_name)
    }

    /// Load rows from explicit source paths. The data-dir resolver may point
    /// `.env` and `config.json` at different roots (when only one has been
    /// migrated), so each file gets its own path.
    fn load_rows_from(env_path: &std::path::Path, json_path: &std::path::Path, module_name: &str) -> Vec<EditorRow> {
        let mut rows: Vec<EditorRow> = Vec::new();

        if let Ok(content) = std::fs::read_to_string(env_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let value = v.trim().to_string();
                    rows.push(EditorRow {
                        source: "env".into(),
                        path: vec![Seg::Key(k.trim().to_string())],
                        value: value.clone(),
                        cursor: value.chars().count(),
                        is_secret: true,
                        kind: RowKind::Scalar,
                        orig_kind: ValueKind::Str,
                        add_base: String::new(),
                        original: value.clone(),
                    });
                }
            }
        }

        rows.push(EditorRow {
            source: "env".into(),
            path: vec![],
            value: String::new(),
            cursor: 0,
            is_secret: false,
            kind: RowKind::AddMap,
            orig_kind: ValueKind::Str,
            add_base: String::new(),
            original: String::new(),
        });

        if let Ok(content) = std::fs::read_to_string(json_path) {
            if let Ok(root) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(obj) = root.as_object() {
                    for (k, val) in obj {
                        if k == "module_specific" {
                            if let Some(ms) = val.as_object() {
                                rows.push(EditorRow {
                                    source: "json".into(),
                                    path: vec![Seg::Key("module_specific".into())],
                                    value: String::new(),
                                    cursor: 0,
                                    is_secret: false,
                                    kind: RowKind::Group,
                                    orig_kind: ValueKind::Str,
                                    add_base: String::new(),
                                    original: String::new(),
                                });
                                for (mk, mv) in ms {
                                    Self::flatten_value(
                                        &mut rows, "json",
                                        vec![Seg::Key("module_specific".into()), Seg::Key(mk.clone())],
                                        format!("{}.{}", k, mk),
                                        mv,
                                    );
                                }
                                rows.push(EditorRow {
                                    source: "json".into(),
                                    path: vec![Seg::Key("module_specific".into())],
                                    value: String::new(),
                                    cursor: 0,
                                    is_secret: false,
                                    kind: RowKind::AddMap,
                                    orig_kind: ValueKind::Str,
                                    add_base: String::new(),
                                    original: String::new(),
                                });
                            }
                        } else {
                            Self::flatten_value(&mut rows, "json", vec![Seg::Key(k.clone())], k.clone(), val);
                        }
                    }
                }
            }
        }
        rows.push(EditorRow {
            source: "json".into(),
            path: vec![],
            value: String::new(),
            cursor: 0,
            is_secret: false,
            kind: RowKind::AddMap,
            orig_kind: ValueKind::Str,
            add_base: String::new(),
            original: String::new(),
        });
        let _ = module_name;
        rows
    }

    /// Insert `value` into a JSON tree at `path` (creating maps/arrays as needed).
    fn insert_path(root: &mut serde_json::Value, path: &[Seg], value: serde_json::Value) {
        if path.is_empty() {
            *root = value;
            return;
        }
        match &path[0] {
            Seg::Key(k) => {
                let obj = root.as_object_mut().expect("key path needs an object");
                let next_is_idx = matches!(path.get(1), Some(Seg::Idx(_)));
                if path.len() == 1 {
                    obj.insert(k.clone(), value);
                    return;
                }
                let entry = obj.entry(k.clone()).or_insert_with(|| {
                    if next_is_idx {
                        serde_json::Value::Array(vec![])
                    } else {
                        serde_json::Value::Object(Default::default())
                    }
                });
                if next_is_idx && !entry.is_array() {
                    *entry = serde_json::Value::Array(vec![]);
                }
                if !next_is_idx && !entry.is_object() {
                    *entry = serde_json::Value::Object(Default::default());
                }
                Self::insert_path(entry, &path[1..], value);
            }
            Seg::Idx(i) => {
                let arr = root.as_array_mut().expect("index path needs an array");
                while arr.len() <= *i {
                    arr.push(serde_json::Value::Null);
                }
                if path.len() == 1 {
                    arr[*i] = value;
                    return;
                }
                let next_is_key = matches!(path.get(1), Some(Seg::Key(_)));
                let entry = &mut arr[*i];
                if next_is_key && (entry.is_null() || !entry.is_object()) {
                    *entry = serde_json::Value::Object(Default::default());
                }
                Self::insert_path(entry, &path[1..], value);
            }
        }
    }

    /// Remove an edited scalar row: a map key / env var disappears from the
    /// saved file, and removing an array element re-indexes its siblings so the
    /// array stays contiguous.
    fn remove_scalar_row(rows: &mut Vec<EditorRow>, idx: usize) {
        let is_array_el = matches!(rows[idx].path.last(), Some(Seg::Idx(_)));
        if is_array_el {
            let removed_index = match rows[idx].path.last() {
                Some(Seg::Idx(i)) => *i,
                _ => 0,
            };
            let parent: Vec<Seg> = rows[idx].path[..rows[idx].path.len() - 1].to_vec();
            rows.remove(idx);
            for r in rows.iter_mut() {
                if r.path.len() > parent.len() && r.path[..parent.len()] == parent {
                    if let Some(Seg::Idx(i)) = r.path.last_mut() {
                        if *i > removed_index {
                            *i -= 1;
                        }
                    }
                }
            }
        } else {
            rows.remove(idx);
        }
    }

    /// Write the edited rows back to `.env` + `config.json`.
    fn save_editor(&mut self) {
        let Some(ed) = self.editing.take() else { return };
        let label = ed.label.clone();

        let mut env_lines: Vec<String> = Vec::new();
        let mut json_root: serde_json::Value = serde_json::json!({});
        for row in &ed.rows {
            if row.kind != RowKind::Scalar {
                continue;
            }
            if row.source == "env" {
                let key = match row.path.first() {
                    Some(Seg::Key(k)) => k.clone(),
                    _ => String::new(),
                };
                env_lines.push(format!("{}={}", key, row.value));
            } else {
                let mut root = json_root.clone();
                Self::insert_path(&mut root, &row.path, Self::json_value(&row.value, false));
                json_root = root;
            }
        }

        let env_path = ed.dir.join(".env");
        let mut env_content = env_lines.join("\n");
        if !env_content.is_empty() {
            env_content.push('\n');
        }
        let _ = crate::supervisor::write_atomic_0600(&env_path, &env_content);

        let json_path = ed.dir.join("config.json");
        if let Ok(pretty) = serde_json::to_string_pretty(&json_root) {
            let _ = crate::supervisor::write_atomic_0600(&json_path, &pretty);
        }
        crate::app::supervisor_log_global(format!(
            "[supervisor] saved config for {} (.env + config.json)",
            label
        ));
        // Which restart unit the save invalidated, and what it has to say about
        // it. The engine is not a module and has no relaunch key, so its
        // warning is per changed KEY rather than a blanket "restart the module".
        match ed.target {
            EditorTarget::Module => self.last_saved_module = Some(label),
            EditorTarget::Engine => self.last_saved_engine = Some(engine_restart_notes(&ed.rows)),
            EditorTarget::UserDb => {
                // The user-db re-reads its config.json on a short ticker, so a
                // save applies live without a restart.
                self.last_saved_engine = Some(vec![
                    crate::windows::modules::EngineRestartNote {
                        key: "user-db config".to_string(),
                        why: "the user-db re-reads config.json on its ticker",
                    },
                ]);
            }
            EditorTarget::Tui => {
                // The TUI reads its config.json at startup, so a save applies
                // on the next launch.
                self.last_saved_engine = Some(vec![
                    crate::windows::modules::EngineRestartNote {
                        key: "TUI config".to_string(),
                        why: "the TUI reads config.json at startup — restart it to apply",
                    },
                ]);
            }
        }
    }

/// Vertical-line prefix for a row in the tree: each ancestor level shows
/// `│ ` while it still has later siblings, else `  `.
fn tree_prefix(rows: &[EditorRow], i: usize, depth: usize) -> String {
    let mut s = String::new();
    for level in 0..depth {
        let continues = rows[i + 1..].iter().any(|r| {
            r.path.len() > level && r.path[..level] == rows[i].path[..level]
        });
        s.push_str(if continues { "\u{2502} " } else { "  " });
    }
    s
}

/// The row's own label: the last map key, or empty for array elements / "+" rows.
fn row_label(row: &EditorRow) -> String {
    match row.path.last() {
        Some(Seg::Key(k)) => k.clone(),
        _ => String::new(),
    }
}

/// How a masked secret value is shown: non-selected rows stay fully censored,
/// while the selected row reveals only the tail (up to 4 chars) so the operator
/// can verify typed input without exposing the whole secret.
fn secret_row_display(value: &str, selected: bool) -> String {
    if !selected {
        return "*****".to_string();
    }
    let chars: Vec<char> = value.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(4)..].iter().collect();
    format!("*****{}", tail)
}

/// Draw one display line of an editor row.
///
/// `line_no` is the value line to draw (`0` for the row's own line, `n` for a
/// continuation of a multi-line value) and `continuation` indents it under the
/// value column and omits the label. The cursor block is drawn only while
/// `edit_mode` is on and only on the value line the cursor is actually on.
#[allow(clippy::too_many_arguments)]
fn render_editor_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &EditorRow,
    prefix: &str,
    is_selected: bool,
    edit_mode: bool,
    invalid: bool,
    line_no: usize,
    continuation: bool,
) {
    let is_add = matches!(row.kind, RowKind::AddMap | RowKind::AddList);
    let is_group = row.kind == RowKind::Group;
    let label = Self::row_label(row);
    let masked = row.is_secret;
    let row_style = if is_selected {
        Style::default().fg(Color::Black).bg(Color::Cyan)
    } else if is_group {
        Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
    } else if is_add {
        Style::default().fg(Color::Green)
    } else {
        Style::default().fg(Color::White)
    };
    // An invalid value is painted red; a selected row keeps its cyan selection
    // background behind the red text.
    let content_style = if invalid {
        row_style.fg(Color::Red)
    } else {
        row_style
    };
    let label_style = if invalid {
        Style::default().fg(Color::Red)
    } else {
        Style::default().fg(Color::White)
    };

    let mut spans = vec![Span::styled(
        prefix.to_string(),
        Style::default().fg(Color::DarkGray),
    )];

    if is_group {
        // Non-editable object/array key.
        spans.push(Span::styled(label, content_style));
    } else if is_add {
        // "+" row: show "+" plus any pending input. The cursor block appears
        // only while editing, so nav mode shows the pending text plainly.
        let plus_style = if is_selected {
            row_style.add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
        };
        let chars: Vec<char> = row.value.chars().collect();
        let pos = row.cursor.min(chars.len());
        let b: String = chars[..pos].iter().collect();
        let a: String = chars[pos..].iter().collect();
        spans.push(Span::styled("+", plus_style));
        if !row.value.is_empty() {
            if is_selected && edit_mode {
                spans.push(Span::styled(b, content_style));
                spans.push(Span::styled(
                    "\u{2588}",
                    Style::default().fg(Color::White).bg(Color::Red),
                ));
                spans.push(Span::styled(a, content_style));
            } else {
                spans.push(Span::styled(
                    format!("{}{}", b, a),
                    if invalid { content_style } else { Style::default().fg(Color::Green) },
                ));
            }
        }
    } else if masked {
        // `.env` secrets: censored, with only the selected row's tail visible
        // so the operator can confirm what they typed.
        spans.push(if !label.is_empty() {
            Span::styled(format!("{} : ", label), content_style)
        } else {
            Span::raw("")
        });
        spans.push(Span::styled(
            Self::secret_row_display(&row.value, is_selected),
            content_style,
        ));
    } else {
        // `config.json`: a visible value, split across `line_no`.
        if !continuation && !label.is_empty() {
            spans.push(Span::styled(format!("{} : ", label), label_style));
        }
        if continuation {
            // Indent the value's later lines under its first line.
            spans.push(Span::raw("  "));
        }
        let value_lines: Vec<&str> = row.value.split('\n').collect();
        let text = value_lines.get(line_no).copied().unwrap_or("");
        let (cline, ccol) = cursor_line_col(&row.value, row.cursor);
        let chars: Vec<char> = text.chars().collect();
        let pos = ccol.min(chars.len());
        if edit_mode && is_selected && cline == line_no {
            let b: String = chars[..pos].iter().collect();
            let a: String = chars[pos..].iter().collect();
            spans.push(Span::styled(b, content_style));
            spans.push(Span::styled(
                "\u{2588}",
                Style::default().fg(Color::White).bg(Color::Red),
            ));
            spans.push(Span::styled(a, content_style));
        } else {
            spans.push(Span::styled(text.to_string(), content_style));
        }
    }

    let line = Line::from(spans);
    line.render(Rect { x: area.x, y, width: area.width, height: 1 }, buf);
}

/// Render the config editor as a tree: `.env` (censored) and `config.json`
/// (visible) sections, `key : value` rows, `+` rows for maps/arrays/files.
fn render_editor(&mut self, area: Rect, buf: &mut Buffer, is_active: bool, colors: &ColorConfig, prompts: &[PendingPrompt]) {
        let Some(ed) = &mut self.editing else { return };
        if ed.rows.is_empty() {
            ed.selected = 0;
        } else {
            ed.selected = ed.selected.min(ed.rows.len() - 1);
        }

        let border_color = if is_active {
            colors.active_border_color("modules")
        } else {
            colors.border_color("inactive")
        };
        let block = Block::default()
            .title(format!(" config editor · {} ", ed.label))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));
        let inner = area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });
        let mut y = inner.y;

        if !prompts.is_empty() {
            let expiring = prompts
                .iter()
                .filter(|p| p.deadline.saturating_duration_since(Instant::now()).as_secs() <= 10)
                .count();
            let line = Line::from(Span::styled(
                format!(" {} prompts waiting ({} expiring)", prompts.len(), expiring),
                Style::default().fg(Color::Yellow),
            ));
            line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }

        if y < inner.y + inner.height {
            if ed.confirm_save {
                let line = Line::from(Span::styled(
                    " Save changes?  y = save & exit   n = discard & exit   Esc = keep editing ",
                    Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
                ));
                line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
                y += 1;
                // Name the offending rows, so "y" is a knowing choice rather
                // than a blind overwrite: the save still goes through.
                if let Some(warning) = invalid_summary(&ed.rows) {
                    if y < inner.y + inner.height {
                        let line = Line::from(Span::styled(
                            format!(" \u{26a0} {}", warning),
                            Style::default().fg(Color::Black).bg(Color::Red).add_modifier(Modifier::BOLD),
                        ));
                        line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
                        y += 1;
                    }
                }
            } else {
                let help = if ed.edit_mode {
                    " Enter finish \u{00b7} Shift+Enter newline \u{00b7} Esc stop "
                } else {
                    " \u{2191}/\u{2193} or j/k move \u{00b7} Enter edit \u{00b7} Esc save & exit "
                };
                let line = Line::from(Span::styled(help, Style::default().fg(Color::DarkGray)));
                line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
                y += 1;
            }
        }

        let visible = (inner.y + inner.height).saturating_sub(y) as usize;
        let lines = editor_lines(&ed.rows);
        let total = lines.len();
        let selected_line = editor_selected_line(&lines, ed.selected);
        ed.scroll = editor_scroll_for(
            selected_line,
            ed.scroll,
            visible,
            SCROLL_MARGIN,
            total,
        );

        let invalid: std::collections::HashSet<usize> = invalid_rows(&ed.rows)
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        // Counts the continuation lines seen per row so a `RowCont` knows which
        // value line it is drawing, even when scrolled into the middle of a
        // multi-line value (the counter walks from line 0, not from the top of
        // the viewport).
        let mut cont_no: HashMap<usize, usize> = HashMap::new();
        for (pos, line) in lines.iter().enumerate() {
            if pos < ed.scroll {
                if let EditorLine::RowCont { index, .. } = line {
                    *cont_no.entry(*index).or_insert(0) += 1;
                }
                continue;
            }
            if y >= inner.y + inner.height {
                break;
            }
            match line {
                EditorLine::Header { source } => {
                    let header = if source == "env" {
                        ".env (secrets — always censored)"
                    } else {
                        "config.json (settings — visible)"
                    };
                    let hline = Line::from(Span::styled(
                        format!(" {}", header),
                        Style::default().fg(colors.secondary).add_modifier(Modifier::BOLD),
                    ));
                    hline.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
                    y += 1;
                }
                // Blank continuation line after each row (matches the tree look).
                EditorLine::Blank { prefix } => {
                    let sep = Line::from(Span::styled(
                        prefix.clone(),
                        Style::default().fg(Color::DarkGray),
                    ));
                    sep.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
                    y += 1;
                }
                EditorLine::Row { index, prefix } => {
                    let i = *index;
                    let row = &ed.rows[i];
                    let is_selected = i == ed.selected && is_active;
                    Self::render_editor_row(
                        buf,
                        Rect { x: inner.x, y, width: inner.width, height: 1 },
                        y,
                        row,
                        prefix,
                        is_selected,
                        ed.edit_mode,
                        invalid.contains(&i),
                        0,
                        false,
                    );
                    y += 1;
                }
                EditorLine::RowCont { index, prefix } => {
                    let i = *index;
                    let row = &ed.rows[i];
                    let is_selected = i == ed.selected && is_active;
                    let line_no = {
                        let e = cont_no.entry(i).or_insert(0);
                        *e += 1;
                        *e
                    };
                    Self::render_editor_row(
                        buf,
                        Rect { x: inner.x, y, width: inner.width, height: 1 },
                        y,
                        row,
                        prefix,
                        is_selected,
                        ed.edit_mode,
                        invalid.contains(&i),
                        line_no,
                        true,
                    );
                    y += 1;
                }
            }
        }

        block.render(area, buf);
    }    fn commit_add_map(rows: &mut Vec<EditorRow>, idx: usize) {
        let input = rows[idx].value.clone();
        let (key, rhs) = match input.split_once('=') {
            Some((k, r)) => (k.trim().to_string(), r.trim().to_string()),
            None => return, // need `key=value`
        };
        if key.is_empty() {
            return;
        }
        let value: serde_json::Value = if rhs.starts_with('[') && rhs.ends_with(']') {
            let inner = &rhs[1..rhs.len().saturating_sub(1)];
            let items: Vec<String> = inner
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            serde_json::Value::Array(items.into_iter().map(serde_json::Value::String).collect())
        } else {
            Self::json_value(&rhs, false)
        };

        let base = rows[idx].add_base.clone();
        let mut parent = rows[idx].path.clone();
        parent.push(Seg::Key(key.clone()));
        let new_display = if base.is_empty() { key.clone() } else { format!("{}.{}", base, key) };

        let mut new_rows = Vec::new();
        let src = rows[idx].source.clone();
        Self::flatten_value(&mut new_rows, &src, parent, new_display, &value);

        rows[idx].value.clear();
        rows[idx].cursor = 0;
        for (offset, row) in new_rows.into_iter().enumerate() {
            // Everything a "+" row commits is brand new: it has no value on
            // disk to compare against. Clearing `original` is what makes a
            // newly added setting count as a CHANGE in the restart warning
            // rather than looking like a no-op re-save.
            let mut row = row;
            row.original = String::new();
            rows.insert(idx + offset, row);
        }
    }

    /// Commit a "+ add item" row: append the typed text as a new list element.
    fn commit_add_list(rows: &mut Vec<EditorRow>, idx: usize) {
        let input = rows[idx].value.clone();
        let parent = rows[idx].path.clone();
        // Count existing elements under this list (path == parent + one Idx).
        let count = rows
            .iter()
            .filter(|r| {
                r.path.len() == parent.len() + 1
                    && matches!(r.path.last(), Some(Seg::Idx(_)))
                    && r.path[..parent.len()] == parent[..]
            })
            .count();

        let mut elem_path = parent.clone();
        elem_path.push(Seg::Idx(count));
        let base = rows[idx].add_base.clone();
        let new_display = format!("{}[{}]", base, count);

        let mut new_rows = Vec::new();
        let val: serde_json::Value = Self::json_value(&input, false);
        let src = rows[idx].source.clone();
        Self::flatten_value(&mut new_rows, &src, elem_path, new_display, &val);

        rows[idx].value.clear();
        rows[idx].cursor = 0;
        for (offset, row) in new_rows.into_iter().enumerate() {
            // Everything a "+" row commits is brand new: it has no value on
            // disk to compare against. Clearing `original` is what makes a
            // newly added setting count as a CHANGE in the restart warning
            // rather than looking like a no-op re-save.
            let mut row = row;
            row.original = String::new();
            rows.insert(idx + offset, row);
        }
    }

}

/// The config key an edited row belongs to, which is what the reload
/// classification is keyed on.
///
/// The engine's `Config` is flat apart from the four ordering lists, so a
/// nested path is decided by its CONTAINER and never by its leaf:
/// `inputs[0].name` follows `inputs`, not a key called "name". For a `.env`
/// row it is the variable name, which is where the engine keeps the PIN and
/// the JWT secret.
fn edited_config_key(row: &EditorRow) -> Option<&str> {
    match row.path.first() {
        Some(Seg::Key(k)) => Some(k.as_str()),
        _ => None,
    }
}

/// The changed engine settings that will not take effect until the engine is
/// restarted, each with the reason to show the operator.
///
/// Only rows whose value actually CHANGED count. A save re-writes the whole
/// file, so asking "is this key in the file" would report every key on every
/// save and the warning would stop meaning anything; the comparison is against
/// the value the editor loaded. Rows a "+" commit just created are included:
/// they have no original value, and a setting the operator has only just added
/// is exactly as boot-bound as one they edited.
fn engine_restart_notes(rows: &[EditorRow]) -> Vec<EngineRestartNote> {
    let mut notes: Vec<EngineRestartNote> = Vec::new();
    for row in rows {
        if row.kind != RowKind::Scalar || row.value == row.original {
            continue;
        }
        let Some(key) = edited_config_key(row) else { continue };
        if engine_key_reload(key) != Reload::NeedsRestart {
            continue;
        }
        // A key with several rows (the elements of an ordering list, a nested
        // group) is one setting and gets one warning.
        if notes.iter().any(|n| n.key == key) {
            continue;
        }
        notes.push(EngineRestartNote {
            key: key.to_string(),
            why: engine_key_why(key),
        });
    }
    notes
}

impl ModulesWindow {
    /// The row `self.selected` names, clamped into the current grouped view.
    ///
    /// Never fails: the engine row always exists (it is not conditional on any
    /// module), so a selection left pointing past the end of a shrunken module
    /// list resolves to the ENGINE rather than to some module the operator is
    /// not looking at. Every selection consumer goes through here, which is
    /// what keeps one index space for `selected` instead of two.
    fn selected_row(&self, stats: &GlobalStats) -> GroupedRow {
        grouped_rows(stats).get(self.selected).copied().unwrap_or(GroupedRow {
            group: Group::Engine,
            kind: EntryKind::Engine,
        })
    }

    /// The `Action` for a Shift+arrow stage move on the selected row: the
    /// module's name and the DIRECTION the operator asked for.
    ///
    /// The window answers only "which module" — the direction is all it can
    /// know, because the actual move (a jump into another stage, or a reorder
    /// within the in-process chain) depends on the engine's `config.json`
    /// ordering, which the window has no access to. The dispatch, which owns
    /// the supervisor, resolves the direction against the chain order and
    /// refuses the no-ops (input adapters, stage edges). A row that names no
    /// module — a header, the engine — is a no-op here, and the key is still
    /// consumed so it does not fall through to navigation or another binding.
    fn stage_action(&self, stats: &GlobalStats, direction: StageDirection) -> Option<Action> {
        let row = self.selected_row(stats);
        let Some(name) = row.module_name(stats) else {
            return Some(Action::Noop);
        };
        if matches!(row.group, Group::Control | Group::Adapters) {
            return Some(Action::Noop);
        }
        if stats
            .module_entries
            .iter()
            .find(|m| m.name == name)
            .map(|m| m.is_control || m.is_adapter)
            .unwrap_or(false)
        {
            return Some(Action::Noop);
        }
        Some(Action::MoveModuleStage(name, direction))
    }
}

/// The manifest filename the browser looks for (kept in sync with
/// `crate::plugins::MANIFEST_FILENAME`).
const MODULE_MANIFEST_FILENAME: &str = "cockatiel_module_info.json";

/// True when `dir` contains a `cockatiel_module_info.json` directly OR exactly
/// one level below it. The one-level peek is the browser's hint: a folder that
/// leads to a module is tinted yellow. Bounded to one level so a huge tree
/// never turns a keystroke into a recursive scan.
pub fn dir_has_manifest(dir: &Path) -> bool {
    if dir.join(MODULE_MANIFEST_FILENAME).is_file() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && p.join(MODULE_MANIFEST_FILENAME).is_file() {
            return true;
        }
    }
    false
}

/// Read a manifest's declared `name` without a full plugin load (used to label
/// the confirm dialog even when the manifest is otherwise unusable).
fn read_manifest_name(dir: &Path) -> Option<String> {
    let data = std::fs::read_to_string(dir.join(MODULE_MANIFEST_FILENAME)).ok()?;
    let root: serde_json::Value = serde_json::from_str(&data).ok()?;
    root.get("name").and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// List `cwd`'s entries for the browser: the `../` row first, then directories,
/// then files, each alphabetical. Directories that lead to a module (1-level
/// peek) and manifest files carry the colour hint.
pub fn browser_entries(cwd: &Path) -> Vec<BrowserEntry> {
    let mut dirs: Vec<BrowserEntry> = Vec::new();
    let mut files: Vec<BrowserEntry> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(cwd) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = path.is_dir();
            let kind = if is_dir {
                if dir_has_manifest(&path) {
                    BrowserKind::ModuleFolder
                } else {
                    BrowserKind::Other
                }
            } else if name == MODULE_MANIFEST_FILENAME {
                BrowserKind::Manifest
            } else {
                BrowserKind::Other
            };
            let be = BrowserEntry { path, name, is_dir, kind };
            if is_dir {
                dirs.push(be);
            } else {
                files.push(be);
            }
        }
    }
    dirs.sort_by_key(|e| e.name.to_lowercase());
    files.sort_by_key(|e| e.name.to_lowercase());

    let parent = cwd.parent().unwrap_or(cwd).to_path_buf();
    let mut out = Vec::with_capacity(dirs.len() + files.len() + 1);
    out.push(BrowserEntry {
        path: parent,
        name: "../".to_string(),
        is_dir: true,
        kind: BrowserKind::Parent,
    });
    out.extend(dirs);
    out.extend(files);
    out
}

impl ModulesWindow {
    /// Open the add-module browser at `start` (a directory), or the current
    /// working directory when `start` is not a directory.
    fn open_browser(&mut self, start: PathBuf) {
        let cwd = if start.is_dir() {
            start
        } else {
            std::env::current_dir().unwrap_or_default()
        };
        let entries = browser_entries(&cwd);
        self.browser = Some(ModuleBrowser {
            cwd,
            entries,
            selected: 0,
            scroll: 0,
            confirm: None,
            relink: None,
        });
    }

    /// Build the pending-adopt record for a selected manifest file.
    fn pending_adopt_for(&self, manifest: &Path) -> Option<PendingAdopt> {
        let module_dir = manifest.parent()?.to_path_buf();
        let module_name = crate::plugins::load_plugin_quiet(&module_dir)
            .map(|p| p.manifest.name)
            .or_else(|| read_manifest_name(&module_dir))
            .or_else(|| module_dir.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_else(|| "module".to_string());
        let outside = !crate::supervisor::module_is_inside_standard_dir(&module_dir);
        let already_known = crate::supervisor::is_registered(&module_name);
        Some(PendingAdopt {
            module_dir,
            module_name,
            outside,
            already_known,
        })
    }

    /// Handle a key while the browser is open. Returns the resolved action
    /// (`AdoptModule`) or `Some(Action::Noop)` when consumed.
    fn browser_key_impl(&mut self, key: crossterm::event::KeyEvent, _hotkeys: &HotkeyConfig) -> Option<Action> {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        // Borrow the browser state; take() it so we can mutate `self` freely
        // (navigation reloads entries through `self`).
        let mut b = self.browser.take()?;

        // Step 2: relink choice for an outside folder.
        if let Some(pending) = b.relink.clone() {
            match key.code {
                KeyCode::Char('m') | KeyCode::Char('M') => {
                    self.browser = None;
                    return Some(Action::AdoptModule(pending.module_dir, AdoptMode::Move));
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.browser = None;
                    return Some(Action::AdoptModule(pending.module_dir, AdoptMode::Link));
                }
                KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Esc => {
                    b.relink = None;
                    self.browser = Some(b);
                    return Some(Action::Noop);
                }
                _ => {
                    self.browser = Some(b);
                    return Some(Action::Noop);
                }
            }
        }

        // Step 1: confirm.
        if let Some(pending) = b.confirm.clone() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    if pending.outside {
                        // Escalate to the move/link choice.
                        b.confirm = None;
                        b.relink = Some(pending);
                        self.browser = Some(b);
                        return Some(Action::Noop);
                    }
                    self.browser = None;
                    return Some(Action::AdoptModule(pending.module_dir, AdoptMode::InPlace));
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    b.confirm = None;
                    self.browser = Some(b);
                    return Some(Action::Noop);
                }
                _ => {
                    self.browser = Some(b);
                    return Some(Action::Noop);
                }
            }
        }

        // Navigation.
        let total = b.entries.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Char('s') | KeyCode::Down => {
                if total > 0 {
                    b.selected = (b.selected + 1).min(total - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Char('w') | KeyCode::Up => {
                b.selected = b.selected.saturating_sub(1);
            }
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('a') => {
                let parent = b.cwd.parent().map(|p| p.to_path_buf());
                if let Some(parent) = parent {
                    b.cwd = parent;
                    b.selected = 0;
                    b.scroll = 0;
                    b.entries = browser_entries(&b.cwd);
                }
            }
            KeyCode::Esc => {
                self.browser = None;
                return Some(Action::Noop);
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('d') => {
                if let Some(entry) = b.entries.get(b.selected).cloned() {
                    match entry.kind {
                        BrowserKind::Parent => {
                            b.cwd = entry.path;
                            b.selected = 0;
                            b.scroll = 0;
                            b.entries = browser_entries(&b.cwd);
                        }
                        BrowserKind::ModuleFolder => {
                            // A folder that leads to a module: descend into it
                            // so the operator can pick the manifest file.
                            b.cwd = entry.path;
                            b.selected = 0;
                            b.scroll = 0;
                            b.entries = browser_entries(&b.cwd);
                        }
                        BrowserKind::Manifest => {
                            if let Some(pending) = self.pending_adopt_for(&entry.path) {
                                b.confirm = Some(pending);
                            }
                        }
                        BrowserKind::Other => {
                            if entry.is_dir {
                                b.cwd = entry.path;
                                b.selected = 0;
                                b.scroll = 0;
                                b.entries = browser_entries(&b.cwd);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        self.browser = Some(b);
        Some(Action::Noop)
    }

    /// Render the browser, taking over the whole window.
    fn render_browser(&mut self, area: Rect, buf: &mut Buffer, is_active: bool, colors: &ColorConfig) {
        let Some(b) = &mut self.browser else { return };
        let border_color = if is_active {
            colors.active_border_color("modules")
        } else {
            colors.border_color("inactive")
        };
        let block = Block::default()
            .title(" add module ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));
        let inner = area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });
        let mut y = inner.y;

        // Current folder.
        if y < inner.y + inner.height {
            let path = b.cwd.to_string_lossy().to_string();
            Line::from(Span::styled(format!(" {}", path), Style::default().fg(Color::Cyan)))
                .render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }
        // Hint line.
        if y < inner.y + inner.height {
            let help = " j/k move \u{00b7} Enter/l/d open \u{00b7} Backspace/h/a up \u{00b7} Esc cancel ";
            Line::from(Span::styled(help, Style::default().fg(Color::DarkGray)))
                .render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }

        let list_top = y;
        let list_h = (inner.y + inner.height).saturating_sub(list_top) as usize;
        let total = b.entries.len();
        if total > 0 {
            b.selected = b.selected.min(total - 1);
            if b.selected < b.scroll {
                b.scroll = b.selected;
            }
            if list_h > 0 && b.selected >= b.scroll + list_h {
                b.scroll = b.selected + 1 - list_h;
            }
            if list_h > 0 && b.scroll + list_h > total {
                b.scroll = total.saturating_sub(list_h);
            }
        } else {
            b.selected = 0;
            b.scroll = 0;
        }

        if total == 0 && y < inner.y + inner.height {
            Line::from(Span::styled(" (empty)", Style::default().fg(Color::DarkGray)))
                .render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
        }

        for (row, (i, entry)) in (list_top..)
            .zip(b.entries.iter().enumerate().skip(b.scroll).take(list_h.max(1)))
        {
            if row >= inner.y + inner.height {
                break;
            }
            let selected = i == b.selected && is_active;
            let base = match entry.kind {
                BrowserKind::Manifest => Style::default().fg(Color::Green),
                BrowserKind::ModuleFolder => Style::default().fg(Color::Yellow),
                BrowserKind::Parent | BrowserKind::Other => Style::default().fg(Color::Gray),
            };
            let row_style = if selected {
                base.bg(Color::DarkGray).add_modifier(Modifier::BOLD)
            } else {
                base
            };
            let marker = if selected { "\u{25b8} " } else { "  " };
            let mut spans = vec![Span::styled(marker, Style::default().fg(Color::Cyan))];
            let label = if entry.kind == BrowserKind::Parent {
                "../".to_string()
            } else {
                entry.name.clone()
            };
            spans.push(Span::styled(label, row_style));
            if entry.kind == BrowserKind::Parent {
                spans.push(Span::styled(
                    format!("  {}", entry.path.to_string_lossy()),
                    Style::default().fg(Color::DarkGray),
                ));
            } else if entry.is_dir {
                spans.push(Span::styled("/", Style::default().fg(Color::DarkGray)));
            }
            Line::from(spans).render(Rect { x: inner.x, y: row, width: inner.width, height: 1 }, buf);
        }

        block.render(area, buf);
        self.render_browser_dialog(area, buf, colors);
    }

    /// Render the confirm (step 1) or move/link (step 2) dialog over the list.
    fn render_browser_dialog(&self, area: Rect, buf: &mut Buffer, _colors: &ColorConfig) {
        let Some(b) = &self.browser else { return };
        let (title, lines): (&str, Vec<Line>) = if let Some(p) = &b.relink {
            let standard = crate::supervisor::modules_dir();
            (
                " add module ",
                vec![
                    Line::from(Span::styled(
                        format!(" '{}' lives outside the standard modules folder.", p.module_name),
                        Style::default().fg(Color::Yellow),
                    )),
                    Line::from(Span::styled(
                        format!(" Standard location: {}", standard.display()),
                        Style::default().fg(Color::Gray),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        " [m]ove here (deletes the original)   [l]ink   [c]ancel ",
                        Style::default().fg(Color::White),
                    )),
                ],
            )
        } else if let Some(p) = &b.confirm {
            let first = if p.already_known {
                format!(" Module '{}' is already added.", p.module_name)
            } else {
                format!(" Add module '{}'?", p.module_name)
            };
            let second = if p.already_known {
                " Re-add and relaunch it?"
            } else {
                " It will be registered and launched."
            };
            (
                " confirm ",
                vec![
                    Line::from(Span::styled(first, Style::default().fg(Color::Green))),
                    Line::from(Span::styled(second, Style::default().fg(Color::Gray))),
                    Line::from(""),
                    Line::from(Span::styled(
                        " [y]es   [n]o ",
                        Style::default().fg(Color::White),
                    )),
                ],
            )
        } else {
            return;
        };

        let w = 62u16.min(area.width);
        let h = (lines.len() as u16 + 2).min(area.height);
        let x = area.x + (area.width.saturating_sub(w)) / 2;
        let y = area.y + (area.height.saturating_sub(h)) / 2;
        let dialog = Rect { x, y, width: w, height: h };
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow));
        Paragraph::new(lines).block(block).render(dialog, buf);
    }
}

impl ModulesWindow {
    /// Open the config editor for a module: reads prefer the module's data dir
    /// and fall back to the install copy (read-only) when a file is absent;
    /// every save goes to the data dir, never the install dir.
    fn open_module_config_editor(&mut self, label: &str, install_dir: &Path) {
        self.open_module_config_editor_at(label, install_dir, crate::paths::module_data_dir(label));
    }

    pub(crate) fn open_module_config_editor_at(&mut self, label: &str, install_dir: &Path, data_dir: PathBuf) {
        let _ = std::fs::create_dir_all(&data_dir);
        let env_read = crate::paths::resolve_module_file_for(&data_dir, install_dir, ".env");
        let json_read = crate::paths::resolve_module_file_for(&data_dir, install_dir, "config.json");
        // Crawl emulators into the DATA config only when a data config already
        // exists. When the editor is falling back to the install config, do not
        // create a partial data file that would shadow it.
        if data_dir.join("config.json").exists() {
            let _ = crate::supervisor::ensure_terminal_emulator_config(&data_dir);
        }
        let rows = Self::load_rows_from(&env_read, &json_read, label);
        self.editing = Some(ConfigEditor {
            target: EditorTarget::Module,
            label: label.to_string(),
            dir: data_dir,
            rows,
            selected: 0,
            scroll: 0,
            confirm_save: false,
            edit_mode: false,
        });
    }

}

/// Column-manipulation helpers: selection, resize, collapse and drag reorder.
impl ModulesWindow {
    /// The visible columns in display order, from the last rendered layout (or
    /// the full configured order, with profile columns injected, before the
    /// first render).
    fn visible_columns_in_order(&self, stats: &GlobalStats) -> Vec<Column> {
        match &self.last_columns {
            Some(layout) => layout.columns().map(|(c, _, _)| c).collect(),
            None => ordered_columns(&self.column_order, stats),
        }
    }

    /// Grow/shrink the selected column by one cell, recording the result as a
    /// manual width override. Shrinking clamps at the spec minimum (which folds
    /// in the header width), so a header can never be clipped away.
    fn resize_column(&mut self, column: Column, grow: bool) {
        let min = module_columns::min_width(column.clone());
        let current = self
            .column_widths
            .get(&column)
            .copied()
            .or_else(|| self.last_columns.as_ref().map(|l| l.width(&column)))
            .unwrap_or(min);
        let next = if grow {
            current.saturating_add(1)
        } else {
            current.saturating_sub(1).max(min)
        };
        self.column_widths.insert(column, next);
    }

    /// Collapse a column to a `*`, or restore it.
    fn toggle_collapse(&mut self, column: Column) {
        if !self.collapsed.insert(column.clone()) {
            self.collapsed.remove(&column);
        }
    }

    /// The column whose header covers mouse column `column_x`, if any.
    fn column_at(&self, column_x: u16) -> Option<Column> {
        let layout = self.last_columns.as_ref()?;
        let header = self.header_rect?;
        let rel = column_x.saturating_sub(header.x) as usize;
        layout
            .columns()
            .find(|(_, x, w)| rel >= *x && rel < x + w)
            .map(|(c, _, _)| c)
    }

    /// The drop target for an in-flight drag (the column under the mouse).
    fn drop_target_column(&self) -> Option<Column> {
        let (_, mouse_x) = self.dragging_column.clone()?;
        self.column_at(mouse_x)
    }

    /// Move `from` to `to`'s position in the display order, shifting the rest.
    /// Only fixed columns are reorderable; a profile column is derived per
    /// frame, so dragging one is ignored.
    fn reorder_columns(&mut self, from: Column, to: Column) {
        if matches!(from, Column::Profile(_)) || matches!(to, Column::Profile(_)) {
            return;
        }
        let from_idx = match self.column_order.iter().position(|c| c == &from) {
            Some(i) => i,
            None => return,
        };
        let to_idx = match self.column_order.iter().position(|c| c == &to) {
            Some(i) => i,
            None => return,
        };
        let moved = self.column_order.remove(from_idx);
        self.column_order.insert(to_idx, moved);
    }
}

impl ModulesWindow {
    fn enter_cell_action(&mut self, stats: &GlobalStats, row: GroupedRow, column: Column) -> Action {
        match column {
            Column::Module => match row.kind {
                EntryKind::Header => Action::Noop,
                EntryKind::Engine => Action::EditConfig(String::new()),
                EntryKind::Module(_) => Action::EditConfig(
                    row.module_name(stats).unwrap_or_default(),
                ),
            },
            Column::Status => match row.kind {
                EntryKind::Module(_) => {
                    let Some(module) = stats
                        .module_entries
                        .iter()
                        .find(|m| Some(m.name.as_str()) == row.module_name(stats).as_deref())
                    else {
                        return Action::Noop;
                    };
                    let running = matches!(
                        module.status.as_str(),
                        "connected" | "starting" | "building"
                    ) || module_is_building(module);
                    let name = module.name.clone();
                    if running {
                        Action::StopModule(name)
                    } else {
                        Action::StartModule(name)
                    }
                }
                EntryKind::Engine => {
                    if stats.engine_removed {
                        Action::Noop
                    } else if matches!(
                        stats.engine_status.as_str(),
                        "connected" | "starting" | "building"
                    ) {
                        Action::StopModule(String::new())
                    } else {
                        Action::StartModule(String::new())
                    }
                }
                EntryKind::Header => Action::Noop,
            },
            Column::LiveOnly => match row.module_name(stats) {
                Some(name) => {
                    let current = stats
                        .module_entries
                        .iter()
                        .find(|m| m.name == name)
                        .map(|m| m.live_only)
                        .unwrap_or(false);
                    Action::SetLiveOnly(name, !current)
                }
                None => Action::Noop,
            },
            Column::Autostart => match row.module_name(stats) {
                Some(name) => {
                    let current = stats
                        .module_entries
                        .iter()
                        .find(|m| m.name == name)
                        .map(|m| m.autostart)
                        .unwrap_or(false);
                    Action::SetAutostart(name, !current)
                }
                None => Action::Noop,
            },
            Column::Role => row
                .module_name(stats)
                .map(Action::EditModuleAuthority)
                .unwrap_or(Action::Noop),
            Column::Rank => row
                .module_name(stats)
                .map(Action::EditModuleRank)
                .unwrap_or(Action::Noop),
            Column::Cost => row
                .module_name(stats)
                .map(Action::EditModulePrice)
                .unwrap_or(Action::Noop),
            Column::Profile(pc) => match row.module_name(stats) {
                Some(module) => {
                    let is_locked = stats
                        .module_entries
                        .iter()
                        .find(|m| m.name == module)
                        .map(|m| m.profile_locked)
                        .unwrap_or(false);
                    if is_locked {
                        self.dialog = Some(ModuleDialog::Notice {
                            message: "adapters are what dictate if you are live, therefore they can not be disabled."
                                .to_string(),
                        });
                        Action::Noop
                    } else {
                        Action::ToggleProfileMembership {
                            profile: pc.name.clone(),
                            module,
                        }
                    }
                }
                None => Action::Noop,
            },
            _ => Action::Noop,
        }
    }

}

impl Window for ModulesWindow {

    fn selected_module_name(&self, stats: &GlobalStats) -> Option<String> {
        self.selected_row(stats).module_name(stats)
    }

    fn select_module_name(&mut self, name: &str, stats: &GlobalStats) {
        // The cursor follows a module that was moved (Shift+up/down): re-anchor
        // the selection onto its NEW row so the operator is not left staring at
        // whatever row the old index now names (another module, or a header).
        if let Some(idx) = grouped_rows(stats)
            .iter()
            .position(|r| r.module_name(stats).as_deref() == Some(name))
        {
            self.selected = idx;
            let rows = grouped_rows(stats);
            let lines = grouped_lines(&rows);
            self.scroll = grouped_selected_line(&lines, idx);
        }
    }

    fn selection_is_module(&self, stats: &GlobalStats) -> bool {
        // The engine row AND every group header are real selections that are
        // deliberately not a module, and the app's fallback (act on the first
        // known module) is exactly the wrong thing to do with them. Navigation
        // never lands on a header, but a stale selection after a shrunken list
        // can still resolve to one, so the refusal must hold there too.
        self.selected_row(stats).module_index().is_some()
    }

    fn selection_is_engine(&self, stats: &GlobalStats) -> bool {
        // Only the ENGINE row is the engine. The `[ENGINE]` header above it
        // names no module AND no engine, so the two engine-only actions stay
        // guarded on the row itself rather than on the group.
        // Stays `true` for a removed engine: the row is still selected, and
        // answering "no" there would hand the press to that same fallback.
        // Whether there is anything TO restart is a separate question, answered
        // by the action itself (`RestartOutcome::Removed`).
        self.selected_row(stats).is_engine()
    }

    fn pending_link(&self) -> Option<(Rect, String)> {
        match (&self.link_rect, &self.link_url) {
            (Some(rect), Some(url)) => Some((*rect, url.clone())),
            _ => None,
        }
    }

    fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent, _area: Rect) -> Option<Action> {
        use crossterm::event::{MouseButton, MouseEventKind};
        // Column drag-and-drop reorder lives on the header row only; without a
        // rendered header (browser/editor open, or before the first frame) there
        // is nothing to drag.
        let header = self.header_rect?;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if mouse.row == header.y {
                    if let Some(column) = self.column_at(mouse.column) {
                        self.dragging_column = Some((column, mouse.column));
                        return Some(Action::Noop);
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((column, _)) = self.dragging_column.clone() {
                    self.dragging_column = Some((column, mouse.column));
                    return Some(Action::Noop);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some((column, _)) = self.dragging_column.take() {
                    if let Some(drop) = self.column_at(mouse.column) {
                        self.reorder_columns(column, drop);
                    }
                    return Some(Action::Noop);
                }
            }
            _ => {}
        }
        None
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, is_active: bool, stats: &GlobalStats, colors: &ColorConfig, hotkeys: &HotkeyConfig, prompts: &[PendingPrompt]) {
        // Add-module browser takes over the whole window.
        if self.browser.is_some() {
            self.render_browser(area, buf, is_active, colors);
            return;
        }
        // Config editor takes over the whole window.
        if self.editing.is_some() {
            self.render_editor(area, buf, is_active, colors, prompts);
            return;
        }

        let border_color = if is_active {
            colors.active_border_color("modules")
        } else {
            colors.border_color("inactive")
        };

        let block = Block::default()
            .title(" modules ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));

        let inner = area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });

        // Hotkey bar: wrapped to this window's width, so hints are no longer
        // clipped off the right edge on a narrow terminal. `inner` is shadowed
        // with the bar's content rect, so every bound below already stops short
        // of any rows the wrapped bar claims.
        //
        // It also NARROWS to the selected row: the engine is not a module, so
        // start/stop/delete are refused on its row, and advertising keys whose
        // press does nothing would be a bar that lies. `format_window_selected`
        // (not `format_window`) is what makes the narrowing real — the other
        // appends every binding in the window's map regardless of the order.
        //
        // The selected row is resolved ONCE, here, and used by the bar AND the
        // list below: with the engine in the list, `selected` indexes the
        // combined rows rather than `module_entries`, and the two have to agree
        // on which row that is or the bar describes a row the highlight is not
        // on.
        let rows = grouped_rows(stats);
        let total_rows = rows.len();
        let selected = clamp_selected(self.selected, total_rows);
        // Cannot be out of range: the clamp keeps `selected` inside the list
        // and the list always contains the engine header + engine row.
        let selected_row = rows[selected];
        let mut hotkey_text = "nav:[w|a|s|d|arrows]  move:[shift+w/s]  resize:[shift+a/d]".to_string();
        if !matches!(selected_row.kind, EntryKind::Header) {
            hotkey_text.push_str("  edit:[enter]");
        }
        let mut window_hints = hotkeys.format_window_selected(
            "modules",
            hint_labels(selected_row, stats.engine_removed),
            &[],
        );
        // `popout` is a GLOBAL binding (Ctrl+T), not in the modules map.
        let global_popout = hotkeys.format_global_actions(&["popout"]);
        if !global_popout.is_empty() {
            if !window_hints.is_empty() {
                window_hints.push(' ');
            }
            window_hints.push_str(&global_popout);
        }
        if !window_hints.is_empty() {
            hotkey_text.push(' ');
            hotkey_text.push_str(&window_hints);
        }
        let hotkey = crate::windows::hotkey_wrap::layout(
            &[(hotkey_text, Style::default().fg(Color::DarkGray))],
            area,
            inner,
        );
        let inner = hotkey.content;

        // Modules that currently have an unanswered prompt waiting. Resolved
        // before the header because a waiting module's longer status must be
        // counted in the natural column widths for this frame.
        let prompts_waiting: std::collections::HashSet<&str> =
            prompts.iter().map(|p| p.prompt.origin.as_str()).collect();

        // Column widths for this frame: computed once from every module, the
        // engine row and the group headers, then allocated to the pane. The
        // header and every row below share the same layout, so labels sit over
        // their values and no row can push past the pane edge.
        // The rightmost inner cell belongs to the minimap, so the table gets
        // everything left of it. The strip is only drawn when the pane is wide
        // enough to leave at least one table cell beside it.
        let list_width = inner.width.saturating_sub(1);
        let ordered = ordered_columns(&self.column_order, stats);
        let natural = natural_column_widths(stats, &prompts_waiting);
        let overrides = ColumnOverrides {
            collapsed: self.collapsed.clone(),
            widths: self.column_widths.clone(),
        };
        let columns = ColumnLayout::new(list_width as usize, ordered, &natural, &overrides);
        debug_assert!(columns.used() <= list_width as usize);
        // Remember the layout and the header's absolute rect so the mouse can
        // hit-test columns and drive drag-and-drop reordering next frame.
        self.last_columns = Some(columns.clone());
        self.header_rect = Some(Rect {
            x: inner.x,
            y: inner.y,
            width: list_width,
            height: 1,
        });
        let header = columns.header_line();
        Line::from(Span::styled(
            header,
            Style::default().fg(Color::DarkGray).add_modifier(Modifier::BOLD),
        ))
        .render(Rect { x: inner.x, y: inner.y, width: list_width, height: 1 }, buf);
        // A grip handle at the header's right edge tells mouse users the
        // columns are draggable/resizable.
        if (list_width as usize) > columns.used() {
            let handle_x = inner.x + list_width.saturating_sub(1);
            Line::from(Span::styled("⋮", Style::default().fg(Color::DarkGray)))
                .render(Rect { x: handle_x, y: inner.y, width: 1, height: 1 }, buf);
        }
        // While dragging a header, hint the drop target with an underline.
        if let Some(drop) = self.drop_target_column() {
            if columns.is_visible(&drop) {
                let text = if self.collapsed.contains(&drop) {
                    "*".to_string()
                } else {
                    columns.cell(&drop, drop.header())
                };
                Line::from(Span::styled(
                    text,
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::UNDERLINED | Modifier::BOLD),
                ))
                .render(
                    Rect {
                        x: inner.x + columns.x(&drop) as u16,
                        y: inner.y,
                        width: columns.width(&drop) as u16,
                        height: 1,
                    },
                    buf,
                );
            }
        }
        // Highlight the focused column's header cell (column mode).
        if let Some(sel) = self.column_selected.clone() {
            if columns.is_visible(&sel) {
                let text = if self.collapsed.contains(&sel) {
                    "*".to_string()
                } else {
                    columns.cell(&sel, sel.header())
                };
                Line::from(Span::styled(
                    text,
                    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                ))
                .render(
                    Rect {
                        x: inner.x + columns.x(&sel) as u16,
                        y: inner.y,
                        width: columns.width(&sel) as u16,
                        height: 1,
                    },
                    buf,
                );
            }
        }
        let mut y = inner.y + 1;
        let list_top = y;

        // ── the list: grouped sections, ENGINE first then each stage ──
        //
        // One list, one selection, one scroll. The modules are grouped by
        // pipeline stage ([ENGINE], then input adapters, then the pre/in/post
        // stages), each group headed by a display-only `[NAME]` line. The engine
        // is row [`ENGINE_ROW`] under the `[ENGINE]` header — a real, selectable
        // row, not a status line.
        //
        // Scrolling runs over DISPLAY LINES (`grouped_lines`): each group's
        // header is preceded by a blank separator line that is NOT a row, and
        // those separators still consume screen rows, so a scroll that counted
        // only rows would let the selected row fall off the bottom of the
        // viewport at a group boundary. Selection stays in row space; the two
        // meet at `grouped_selected_line`.
        let engine_status_color = if stats.engine_status == "connected" && !stats.engine_removed {
            colors.status_color("online")
        } else {
            colors.status_color("offline")
        };
        // "There is a live engine to talk to" — the ONE fact the row's colour,
        // its text and its PAUSED badge all hang off. False once the operator
        // has removed the engine, whatever `engine_status` still says: a late
        // `Disconnected` must not be able to put a connection back on screen.
        let engine_live = !stats.engine_removed && stats.engine_status == "connected";
        // One phase for the whole frame: every waiting module blinks together.
        let prompt_flash_on = crate::app::AppState::prompt_flash_on(stats.pause_flash_tick);

        let lines = grouped_lines(&rows);
        let selected_line = grouped_selected_line(&lines, selected);
        let available_lines = (inner.y + inner.height).saturating_sub(y) as usize;
        // Derive AND persist the scroll each frame. `scroll_for` keeps a
        // SCROLL_MARGIN band at each edge, so the cursor moves freely through
        // the middle and the list slides behind it only near an edge — which
        // needs the scroll to carry across frames.
        self.scroll = scroll_for(selected_line, self.scroll, available_lines, lines.len());
        let scroll = self.scroll;

        let mut rendered_rows: HashMap<String, u16> = HashMap::new();
        for line in &lines[scroll..] {
            if y >= inner.y + inner.height {
                break;
            }
            match line {
                // A group separator: spacing, not a row. Consumes a screen line
                // and nothing else.
                GroupedLine::Blank => {
                    y += 1;
                }
                GroupedLine::Row { index } => {
                    let row = rows[*index];
                    let is_selected = *index == selected && is_active;
                    let (line, name) = match row.kind {
                        EntryKind::Header => {
                            let row_style = if is_selected {
                                Style::default().fg(Color::Black).bg(Color::Cyan)
                            } else {
                                Style::default()
                            };
                            // The group header's right column shows the ms sum
                            // for the stage (its category average), in the same
                            // fixed ms column as the rows below it, so the
                            // header and its modules line up. No label — the ms
                            // column is self-explanatory next to the row
                            // values.
                            //
                            // The `[ENGINE]` header shows NOTHING there: the
                            // engine's end-to-end total (and now the messages/
                            // minute throughput) live on the ENGINE ROW, the
                            // one place the engine actually displays its own
                            // numbers. Showing the total twice (header + row)
                            // is redundant.
                            let header_name = header_label(row.group);
                            let sum_ms = match row.group {
                                Group::Engine => 0.0,
                                _ => group_total_ms(stats, row.group),
                            };
                            // The engine header stays blank in the ms column
                            // (the engine row shows its own total + throughput).
                            let ms_text = if row.group == Group::Engine {
                                String::new()
                            } else {
                                format_ms(Some(sum_ms))
                            };
                            // The group name fills everything left of TIME; the
                            // stage's ms sum is right-aligned in the TIME cell.
                            let (name_x, name_width) = columns.header_name_span();
                            let header_style = if is_selected {
                                row_style
                            } else {
                                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                            };
                            let mut spans = Vec::new();
                            let mut cursor = 0usize;
                            push_cell_at(
                                &mut spans,
                                &mut cursor,
                                name_x,
                                row_style,
                                module_columns::fit(&header_name, name_width, Align::Left),
                                header_style,
                            );
                            if columns.is_visible(&Column::Time) {
                                let time_style = if is_selected {
                                    row_style
                                } else {
                                    Style::default().fg(ms_color(Some(sum_ms)))
                                };
                                push_cell_at(
                                    &mut spans,
                                    &mut cursor,
                                    columns.x(&Column::Time),
                                    row_style,
                                    columns.cell(&Column::Time, &ms_text),
                                    time_style,
                                );
                            }
                            (Line::from(spans), None)
                        }
                        EntryKind::Engine => {
                            // The engine is a different KIND of thing from a
                            // module, but it is not named differently on
                            // screen: it is padded to the SAME name column as a
                            // module so its status lines up with every other
                            // status in the window. What separates it is the
                            // name itself (`cockatiel-engine`, no module has
                            // that), its own status colour, the PAUSED badge,
                            // and the engine-only actions the row can fire.
                            let row_style = if is_selected {
                                Style::default().fg(Color::Black).bg(Color::Cyan)
                            } else {
                                Style::default()
                            };
                            // The row is STILL the engine's row after a removal —
                            // it is the record of "this TUI has no engine", and
                            // it is where the operator comes back to (`E`) to
                            // read `shutdown_on_request` and relaunch. What it
                            // must not show is a connection that no longer
                            // exists, so the status becomes a flat "no engine"
                            // instead of the last known connection, and the
                            // PAUSED badge (a fact about a live gate) goes with
                            // it.
                            let status_text = if stats.engine_removed {
                                ENGINE_REMOVED_STATUS
                            } else {
                                stats.engine_status.as_str()
                            };
                            let total_ms = engine_total_ms(stats);
                            let total_text = format_ms(Some(total_ms));
                            let badge = engine_badge(
                                engine_live,
                                stats.pipeline_paused,
                                stats.blocked_reason.as_deref(),
                                stats.resume_when_unblocked,
                                crate::app::AppState::pause_flash_on(stats.pause_flash_tick),
                            );
                            // Build each cell as a positioned span, then sort by
                            // x so the engine row stays correct under any column
                            // reorder (`push_cell_at` only moves forward).
                            let mut cells: Vec<(usize, String, Style)> = Vec::new();
                            if columns.is_visible(&Column::Module) {
                                cells.push((
                                    columns.x(&Column::Module),
                                    columns.cell(&Column::Module, "cockatiel-engine"),
                                    row_style.fg(if is_selected { Color::Black } else { Color::White }),
                                ));
                            }
                            if columns.is_visible(&Column::Status) {
                                cells.push((
                                    columns.x(&Column::Status),
                                    columns.cell(&Column::Status, status_text),
                                    row_style.fg(if is_selected { Color::Black } else { engine_status_color }),
                                ));
                            }
                            if columns.is_visible(&Column::Time) {
                                cells.push((
                                    columns.x(&Column::Time),
                                    columns.cell(&Column::Time, &total_text),
                                    row_style.fg(if is_selected { Color::Black } else { ms_color(Some(total_ms)) }),
                                ));
                            }
                            if columns.is_visible(&Column::Ping) {
                                cells.push((
                                    columns.x(&Column::Ping),
                                    columns.cell(&Column::Ping, "-"),
                                    row_style.fg(if is_selected { Color::Black } else { Color::DarkGray }),
                                ));
                            }
                            if columns.is_visible(&Column::Ram) {
                                cells.push((
                                    columns.x(&Column::Ram),
                                    columns.cell(&Column::Ram, &format_ram(stats.engine_ram_bytes)),
                                    row_style.fg(if is_selected { Color::Black } else { ram_color(stats.engine_ram_bytes) }),
                                ));
                            }
                            if columns.is_visible(&Column::Semver) {
                                cells.push((
                                    columns.x(&Column::Semver),
                                    columns.cell(&Column::Semver, &stats.engine_version),
                                    row_style.fg(if is_selected { Color::Black } else { Color::DarkGray }),
                                ));
                            }
                            if columns.is_visible(&Column::Git) {
                                cells.push((
                                    columns.x(&Column::Git),
                                    columns.cell(&Column::Git, &stats.engine_git_commit),
                                    row_style.fg(if is_selected { Color::Black } else { Color::DarkGray }),
                                ));
                            }
                            // Flashing PAUSED/BLOCKED in the space before the
                            // next visible column, truncated to whatever that
                            // span is once the columns have been allocated.
                            // BLOCKED (a fault) is red; PAUSED (a live gate
                            // doing its job) uses the stopped colour.
                            if let Some(badge) = badge {
                                let (badge_x, badge_width) =
                                    columns.span_between(&Column::Ram, &Column::Semver);
                                if badge_width > 0 {
                                    let badge_color = if stats.blocked_reason.is_some() {
                                        Color::Red
                                    } else {
                                        colors.status_color("stopped")
                                    };
                                    cells.push((
                                        badge_x,
                                        module_columns::fit(&badge, badge_width, Align::Right),
                                        row_style
                                            .fg(if is_selected { Color::Black } else { badge_color })
                                            .add_modifier(Modifier::BOLD),
                                    ));
                                }
                            }
                            cells.sort_by_key(|(x, _, _)| *x);
                            // Tint the focused column on the engine row too;
                            // the selected row+column intersection gets a
                            // distinct cell highlight.
                            if let Some(sel) = self.column_selected.clone() {
                                if columns.is_visible(&sel) {
                                    let sx = columns.x(&sel);
                                    for (x, _, style) in cells.iter_mut() {
                                        if *x == sx {
                                            if is_selected {
                                                *style = Style::default()
                                                    .fg(Color::Black)
                                                    .bg(Color::Yellow)
                                                    .add_modifier(Modifier::BOLD);
                                            } else {
                                                *style = style.add_modifier(Modifier::REVERSED);
                                            }
                                        }
                                    }
                                }
                            }
                            let mut spans = Vec::new();
                            let mut cursor = 0usize;
                            for (x, text, style) in cells {
                                push_cell_at(&mut spans, &mut cursor, x, row_style, text, style);
                            }
                            (Line::from(spans), None)
                        }
                        EntryKind::Module(mi) => {
                            let module = &stats.module_entries[mi];
                            let waiting = prompts_waiting.contains(module.name.as_str());
                            let building = !waiting && module_is_building(module);
                            let status_text = if waiting {
                                "waiting for prompt".to_string()
                            } else if building {
                                format!(
                                    "building {}%",
                                    module.build_percent.unwrap_or(0).min(100)
                                )
                            } else {
                                module.status.clone()
                            };
                            let status_color = if waiting {
                                Color::Cyan
                            } else if building {
                                colors.status_color("building")
                            } else {
                                colors.status_color(&module.status)
                            };
                            // Selection wins in both phases; otherwise a
                            // waiting module lights its whole row on the on
                            // phase. Cell foregrounds are applied on top of
                            // this row style.
                            let row_style = if is_selected {
                                Style::default().fg(Color::Black).bg(Color::Cyan)
                            } else if waiting && prompt_flash_on {
                                Style::default().bg(Color::DarkGray)
                            } else {
                                Style::default()
                            };
                            // Every cell is fitted to its allocated column, so
                            // a long name/status/tier/price truncates with `…`
                            // instead of moving the columns after it.
                            let mut spans = Vec::new();
                            let mut cursor = 0usize;
                            for (column, x, col_w) in columns.columns() {
                                let (text, mut style) = match &column {
                                    Column::Module => (
                                        module_display_name(stats, mi),
                                        row_style.fg(module_name_color(&module.color, is_selected, module.is_remote)),
                                    ),
                                    Column::Status => (
                                        status_text.clone(),
                                        // Cyan-on-cyan is invisible on the
                                        // selected row, so selection keeps the
                                        // black foreground.
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            status_color
                                        }),
                                    ),
                                    Column::Role => (
                                        authority_tag(module.authority).to_string(),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            authority_color(module.authority)
                                        }),
                                    ),
                                    Column::Rank => (
                                        format_rank(module.min_rank),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            crate::rank_chart::chart()
                                                .color_for_rank(module.min_rank)
                                                .unwrap_or(Color::Yellow)
                                        }),
                                    ),
                                    Column::Cost => (
                                        format_price(module.price),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Profile(pc) => {
                                        // Adapters are always-on and can never be
                                        // toggled in or out of a profile, so they
                                        // show a dim `X` instead of a membership dot
                                        // to signal they are not editable here.
                                        if module.profile_locked {
                                            (
                                                "X".to_string(),
                                                row_style.fg(if is_selected {
                                                    Color::Black
                                                } else {
                                                    Color::DarkGray
                                                }),
                                            )
                                        } else {
                                            let member =
                                                module.profiles.iter().any(|p| p == &pc.name);
                                            let color = module
                                                .profile_styles
                                                .get(&pc.name)
                                                .and_then(|(_, hex)| parse_hex_color(hex))
                                                .unwrap_or(Color::Gray);
                                            let mut cell_style =
                                                row_style.fg(if is_selected {
                                                    Color::Black
                                                } else {
                                                    color
                                                });
                                            // The active profile's dot is shown
                                            // inverted (its colour becomes the
                                            // background); inactive dots keep the
                                            // plain coloured foreground.
                                            if !is_selected && pc.name == stats.active_profile {
                                                cell_style =
                                                    cell_style.add_modifier(Modifier::REVERSED);
                                            }
                                            (
                                                if member {
                                                    "●".to_string()
                                                } else {
                                                    String::new()
                                                },
                                                cell_style,
                                            )
                                        }
                                    }
                                    Column::LiveOnly => (
                                        if module.live_only { "L" } else { "" }.to_string(),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Autostart => (
                                        if module.autostart { "A" } else { "" }.to_string(),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Semver => (
                                        module.version.clone(),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Git => (
                                        module.git_commit.clone(),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Time => (
                                        format_ms(module.avg_ms),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            ms_color(module.avg_ms)
                                        }),
                                    ),
                                    Column::LastContact => (
                                        last_contact_cell(
                                            stats.refresh_while_unfocused,
                                            is_active,
                                            stats.last_tick_ms,
                                            stats.last_seen_for(&module.name),
                                        ),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Ping => (
                                        format_ping(module.ping_ms),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            Color::DarkGray
                                        }),
                                    ),
                                    Column::Ram => (
                                        format_ram(module.ram_bytes),
                                        row_style.fg(if is_selected {
                                            Color::Black
                                        } else {
                                            ram_color(module.ram_bytes)
                                        }),
                                    ),
                                };
                                if self.column_selected.as_ref() == Some(&column) {
                                    if is_selected {
                                        // Selected row + selected column: the
                                        // spreadsheet target cell, clearly
                                        // distinct from both highlights.
                                        style = Style::default()
                                            .fg(Color::Black)
                                            .bg(Color::Yellow)
                                            .add_modifier(Modifier::BOLD);
                                    } else {
                                        style = style.add_modifier(Modifier::REVERSED);
                                    }
                                }
                                if column == Column::Semver && !is_selected {
                                    if x > cursor {
                                        spans.push(Span::styled(" ".repeat(x - cursor), row_style));
                                    }
                                    let fitted = columns.cell(&column, &text);
                                    cursor = x + module_columns::display_width(&fitted);
                                    spans.extend(semver_spans(&fitted, style));
                                } else if column == Column::Status && building {
                                    if let Some(bar) = build_status_spans(module, col_w, style) {
                                        if x > cursor {
                                            spans.push(Span::styled(" ".repeat(x - cursor), row_style));
                                        }
                                        cursor = x + col_w;
                                        spans.extend(bar);
                                    } else {
                                        push_cell_at(
                                            &mut spans,
                                            &mut cursor,
                                            x,
                                            row_style,
                                            columns.cell(&column, &text),
                                            style,
                                        );
                                    }
                                } else {
                                    push_cell_at(
                                        &mut spans,
                                        &mut cursor,
                                        x,
                                        row_style,
                                        columns.cell(&column, &text),
                                        style,
                                    );
                                }
                            }
                            (
                                Line::from(spans),
                                Some(module.name.clone()),
                            )
                        }
                    };
                    line.render(Rect { x: inner.x, y, width: list_width, height: 1 }, buf);
                    if let Some(name) = name {
                        rendered_rows.insert(name, y);
                    }
                    y += 1;
                }
            }
        }

        // ── the minimap: a one-cell overview on the list's right edge ──
        //
        // It covers the LIST viewport only, not the whole pane: the strip must
        // stop where the list stops or a long scroll bar would paint over the
        // [DATABASES]/[PLATFORMS] sections below.
        if inner.width >= 2 && !lines.is_empty() {
            let (height, thumb_start, thumb_len) =
                minimap_geometry(lines.len(), available_lines, scroll);
            if height > 0 {
                let markers = minimap_markers(
                    stats,
                    &rows,
                    &lines,
                    &prompts_waiting,
                    height,
                );
                let x = inner.x + inner.width - 1;
                for row in 0..height {
                    let in_thumb = row >= thumb_start && row < thumb_start + thumb_len;
                    let marker = markers.get(row).copied().flatten();
                    // A prompt-only marker blinks: on the dark phase it yields
                    // to the track/thumb. A cell that is BOTH error and prompt
                    // stays visible in both phases — purple when lit, red when
                    // dark — so the error can never blink out of sight.
                    let visible_marker = match marker {
                        Some(MinimapMarker::Prompt) if !prompt_flash_on => None,
                        Some(MinimapMarker::Both) if !prompt_flash_on => Some(MinimapMarker::Error),
                        other => other,
                    };
                    let (symbol, fg) = match visible_marker {
                        Some(MinimapMarker::Error) => ("█", Some(Color::Red)),
                        Some(MinimapMarker::Prompt) => ("█", Some(Color::LightBlue)),
                        Some(MinimapMarker::Both) => ("█", Some(Color::Magenta)),
                        None if in_thumb => (" ", None),
                        None => ("│", Some(Color::DarkGray)),
                    };
                    let mut style = Style::default();
                    if let Some(fg) = fg {
                        style = style.fg(fg);
                    }
                    if in_thumb {
                        style = style.bg(Color::DarkGray);
                    }
                    Line::from(Span::styled(symbol, style)).render(
                        Rect {
                            x,
                            y: list_top + row as u16,
                            width: 1,
                            height: 1,
                        },
                        buf,
                    );
                }
            }
        }

        // Blank line
        y += 1;

        // ── [DATABASES] section ──
        if y < inner.y + inner.height {
            let header = Line::from(Span::styled("  [DATABASES]:", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
            header.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }

        let at_limit = stats.db_size_mb > (stats.db_target_mb as f32 * 0.95);
        let db_status = if at_limit {
            "NEAR-LIMIT"
        } else if stats.db_size_mb > 0.0 {
            "connected"
        } else {
            "disconnected"
        };
        let db_status_color = if db_status == "connected" {
            colors.status_color("online")
        } else if db_status == "NEAR-LIMIT" {
            colors.status_color("stopped")
        } else {
            colors.status_color("offline")
        };

        if y < inner.y + inner.height {
            let line = Line::from(vec![
                Span::styled("    timeline: ", Style::default().fg(Color::DarkGray)),
                Span::styled(db_status, Style::default().fg(db_status_color)),
                Span::styled(format!(" ({:.1}MB)", stats.db_size_mb), Style::default().fg(Color::DarkGray)),
            ]);
            line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }

        if y < inner.y + inner.height {
            let tl_bk = if stats.timeline_backup {
                ("set", colors.status_color("online"))
            } else {
                ("NONE", Color::Red)
            };
            let ud_bk = if stats.userdb_backup {
                ("set", colors.status_color("online"))
            } else {
                ("NONE", Color::Red)
            };
            let line = Line::from(vec![
                Span::styled("    backup:   timeline=", Style::default().fg(Color::DarkGray)),
                Span::styled(tl_bk.0, Style::default().fg(tl_bk.1)),
                Span::styled(" userdb=", Style::default().fg(Color::DarkGray)),
                Span::styled(ud_bk.0, Style::default().fg(ud_bk.1)),
            ]);
            line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }

        // Blank line
        y += 1;

        // ── [PLATFORMS] section ──
        if y < inner.y + inner.height {
            let header = Line::from(Span::styled("  [PLATFORMS]:", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
            header.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            y += 1;
        }

        let mut platforms: Vec<(&String, &u32)> = stats.platform_counts.iter().collect();
        platforms.sort_by_key(|(_, c)| std::cmp::Reverse(**c));

        if platforms.is_empty() {
            if y < inner.y + inner.height {
                let line = Line::from(Span::styled("    (no platforms connected)", Style::default().fg(Color::DarkGray)));
                line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
            }
        } else {
            for (platform, count) in &platforms {
                if y >= inner.y + inner.height {
                    break;
                }
                let errors = stats.platform_errors.get(*platform).copied().unwrap_or(0);
                let rejected = stats.audit_rejections.get(*platform).copied().unwrap_or(0);
                let platform_color = colors.platform_color(platform);
                let status_color = if errors > 0 {
                    colors.status_color("crashed")
                } else {
                    colors.status_color("online")
                };

                let line = Line::from(vec![
                    Span::styled(format!("    {:<12}", platform), Style::default().fg(platform_color)),
                    Span::styled("CONNECTED", Style::default().fg(status_color)),
                    Span::styled(format!("  {} msgs", count), Style::default().fg(Color::DarkGray)),
                    if errors > 0 {
                        Span::styled(format!("  {} err", errors), Style::default().fg(Color::Red))
                    } else {
                        Span::raw("")
                    },
                    if rejected > 0 {
                        Span::styled(format!("  {} rejected", rejected), Style::default().fg(Color::Yellow))
                    } else {
                        Span::raw("")
                    },
                ]);
                line.render(Rect { x: inner.x, y, width: inner.width, height: 1 }, buf);
                y += 1;
            }
        }

        // Render border on top
        block.render(area, buf);

        // Hotkey bar (already wrapped above).
        Paragraph::new(hotkey.lines).render(hotkey.area, buf);

        // Modal dialog (autostart confirmation / cost / rank editors), drawn as
        // an overlay on top of the list.
        render_dialog(&mut self.dialog, area, buf, colors, stats);
    }

    fn handle_key(&mut self, key: crossterm::event::KeyEvent, stats: &mut GlobalStats) -> Option<Action> {
        let rows = grouped_rows(stats);
        let lines = grouped_lines(&rows);
        let total = rows.len();
        self.selected = clamp_selected(self.selected, total);
        self.scroll = clamp_selected(self.scroll, lines.len());

        use crossterm::event::{KeyCode, KeyModifiers};
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // Enter edits/toggles the highlighted cell for the selected row.
        if key.code == KeyCode::Enter {
            let Some(sel) = self.column_selected.clone() else {
                return Some(Action::Noop);
            };
            let row = self.selected_row(stats);
            return Some(self.enter_cell_action(stats, row, sel));
        }

        // Space remains a profile-cell toggle (existing checkbox behaviour).
        if key.code == KeyCode::Char(' ') && !shift {
            if let Some(Column::Profile(pc)) = self.column_selected.clone() {
                let row = self.selected_row(stats);
                if let Some(module) = row.module_name(stats) {
                    let is_locked = stats
                        .module_entries
                        .iter()
                        .find(|m| m.name == module)
                        .map(|m| m.profile_locked)
                        .unwrap_or(false);
                    if is_locked {
                        self.dialog = Some(ModuleDialog::Notice {
                            message: "adapters are what dictate if you are live, therefore they can not be disabled."
                                .to_string(),
                        });
                        return Some(Action::Noop);
                    }
                    return Some(Action::ToggleProfileMembership {
                        profile: pc.name.clone(),
                        module,
                    });
                }
                return Some(Action::Noop);
            }
        }

        // Shift+W/S (and Shift+Up/Down) move the selected module/group through
        // the pipeline. The dispatcher resolves the move against config.json.
        if shift {
            match key.code {
                KeyCode::Up => return self.stage_action(stats, StageDirection::Earlier),
                KeyCode::Down => return self.stage_action(stats, StageDirection::Later),
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'w') => {
                    return self.stage_action(stats, StageDirection::Earlier)
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'s') => {
                    return self.stage_action(stats, StageDirection::Later)
                }
                KeyCode::Backspace => {
                    return match self.selected_row(stats).module_name(stats) {
                        Some(name) => Some(Action::DeleteModule(name)),
                        None => Some(Action::Noop),
                    };
                }
                _ => {}
            }
            // Shift+A/D (and Shift+Left/Right) resize the highlighted column.
            if let Some(sel) = self.column_selected.clone() {
                match key.code {
                    KeyCode::Left => {
                        self.resize_column(sel, false);
                        return Some(Action::Noop);
                    }
                    KeyCode::Right => {
                        self.resize_column(sel, true);
                        return Some(Action::Noop);
                    }
                    KeyCode::Char(c) if c.eq_ignore_ascii_case(&'a') => {
                        self.resize_column(sel, false);
                        return Some(Action::Noop);
                    }
                    KeyCode::Char(c) if c.eq_ignore_ascii_case(&'d') => {
                        self.resize_column(sel, true);
                        return Some(Action::Noop);
                    }
                    _ => {}
                }
            }
        }

        if key.code == KeyCode::Esc {
            if self.column_selected.is_some() {
                self.column_selected = None;
                return Some(Action::Noop);
            }
            return None;
        }

        if !shift {
            let visible = self.visible_columns_in_order(stats);
            match key.code {
                KeyCode::Left | KeyCode::Char('a') => {
                    self.column_selected = match &self.column_selected {
                        None => visible.last().cloned(),
                        Some(c) => {
                            let idx = visible.iter().position(|v| v == c);
                            idx.and_then(|i| i.checked_sub(1).and_then(|i| visible.get(i)).cloned())
                                .or_else(|| Some(c.clone()))
                        }
                    };
                    return Some(Action::Noop);
                }
                KeyCode::Right | KeyCode::Char('d') => {
                    self.column_selected = match &self.column_selected {
                        None => visible.first().cloned(),
                        Some(c) => {
                            let idx = visible.iter().position(|v| v == c);
                            idx.and_then(|i| visible.get(i + 1).cloned())
                                .or_else(|| Some(c.clone()))
                        }
                    };
                    return Some(Action::Noop);
                }
                KeyCode::Char('s') | KeyCode::Down => {
                    self.selected = next_selectable(self.selected, total, &rows, 1);
                    return Some(Action::Noop);
                }
                KeyCode::Char('w') | KeyCode::Up => {
                    self.selected = next_selectable(self.selected, total, &rows, -1);
                    return Some(Action::Noop);
                }
                _ => {}
            }
        }
        None
    }

    fn start_config_editor(&mut self, target: crate::app::ConfigTarget, label: &str, dir: PathBuf) {
        // Terminal-module and TUI configs get the emulator crawl first: every
        // installed terminal emulator is discovered and pre-linked into
        // `terminal_emulators` (name -> enabled), so the operator toggles flags
        // instead of typing a name that may not resolve.
        if matches!(target, crate::app::ConfigTarget::Module | crate::app::ConfigTarget::Tui) {
            let _ = crate::supervisor::ensure_terminal_emulator_config(&dir);
        }
        let rows = Self::load_rows(label, &dir);
        self.editing = Some(ConfigEditor {
            target: match target {
                crate::app::ConfigTarget::Engine => EditorTarget::Engine,
                crate::app::ConfigTarget::Module => EditorTarget::Module,
                crate::app::ConfigTarget::UserDb => EditorTarget::UserDb,
                crate::app::ConfigTarget::Tui => EditorTarget::Tui,
            },
            label: label.to_string(),
            dir,
            rows,
            selected: 0,
            scroll: 0,
            confirm_save: false,
            edit_mode: false,
        });
    }

    fn start_module_config_editor(&mut self, label: &str, install_dir: &Path) {
        ModulesWindow::open_module_config_editor(self, label, install_dir);
    }


    fn config_editor_target(&self, stats: &GlobalStats) -> Option<(crate::app::ConfigTarget, String, PathBuf)> {
        // Only the engine is answerable from in here: its files are its own and
        // no plugin list contains it, so `Action::EditConfig` would otherwise
        // have nothing to open. A module row returns None so the caller
        // resolves the module's directory from the plugin manifest, which is
        // where that knowledge lives. A header row returns None too — a stage
        // name has no config to edit.
        match self.selected_row(stats).kind {
            EntryKind::Engine => Some((
                crate::app::ConfigTarget::Engine,
                ENGINE_ROW_LABEL.to_string(),
                crate::supervisor::engine_dir(),
            )),
            _ => None,
        }
    }

    fn in_editor(&self) -> bool {
        self.editing.is_some()
    }

    fn editing_dir(&self) -> Option<&Path> {
        self.editing.as_ref().map(|e| e.dir.as_path())
    }

    fn in_browser(&self) -> bool {
        self.browser.is_some()
    }

    fn browser_key(&mut self, key: crossterm::event::KeyEvent, hotkeys: &HotkeyConfig) -> Option<Action> {
        self.browser_key_impl(key, hotkeys)
    }

    fn open_module_browser(&mut self, start: PathBuf) {
        self.open_browser(start);
    }

    fn in_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    fn dialog_key(&mut self, key: crossterm::event::KeyEvent) -> Option<Action> {
        self.dialog_key_with_hotkeys(key, &crate::hotkeys::default_hotkeys())
    }

    fn dialog_key_with_hotkeys(
        &mut self,
        key: crossterm::event::KeyEvent,
        hotkeys: &HotkeyConfig,
    ) -> Option<Action> {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let dialog = self.dialog.take()?;
        match dialog {
            // Any key dismisses a plain notice (the dialog was already taken, so
            // leaving it out closes it).
            ModuleDialog::Database { days_input, confirm } => {
                let parse_days = |s: &str| -> Option<u32> { s.parse::<u32>().ok().filter(|d| *d > 0) };
                if confirm {
                    return match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => parse_days(&days_input)
                            .map(Action::DbCleanup)
                            .or(Some(Action::Noop)),
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(Action::Noop),
                        _ => {
                            self.dialog = Some(ModuleDialog::Database {
                                days_input,
                                confirm: false,
                            });
                            Some(Action::Noop)
                        }
                    };
                }
                match key.code {
                    KeyCode::Esc => Some(Action::Noop),
                    KeyCode::Char('r') => {
                        self.dialog = Some(ModuleDialog::Database {
                            days_input,
                            confirm: false,
                        });
                        Some(Action::DbManagerRefresh)
                    }
                    KeyCode::Char('p') => {
                        let action = parse_days(&days_input)
                            .map(Action::DbCleanupPreview)
                            .unwrap_or(Action::Noop);
                        self.dialog = Some(ModuleDialog::Database {
                            days_input,
                            confirm: false,
                        });
                        Some(action)
                    }
                    KeyCode::Char('e') => {
                        if parse_days(&days_input).is_some() {
                            self.dialog = Some(ModuleDialog::Database {
                                days_input,
                                confirm: true,
                            });
                        } else {
                            self.dialog = Some(ModuleDialog::Database {
                                days_input,
                                confirm: false,
                            });
                        }
                        Some(Action::Noop)
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() && days_input.len() < 5 => {
                        self.dialog = Some(ModuleDialog::Database {
                            days_input: format!("{days_input}{c}"),
                            confirm: false,
                        });
                        Some(Action::Noop)
                    }
                    KeyCode::Backspace => {
                        let mut input = days_input;
                        input.pop();
                        self.dialog = Some(ModuleDialog::Database {
                            days_input: input,
                            confirm: false,
                        });
                        Some(Action::Noop)
                    }
                    _ => {
                        self.dialog = Some(ModuleDialog::Database {
                            days_input,
                            confirm: false,
                        });
                        Some(Action::Noop)
                    }
                }
            }
            ModuleDialog::Notice { .. } => Some(Action::Noop),
            ModuleDialog::AddMenu { mut selected } => match key.code {
                KeyCode::Esc => Some(Action::Noop),
                KeyCode::Up | KeyCode::Char('w') => {
                    selected = selected.saturating_sub(1);
                    self.dialog = Some(ModuleDialog::AddMenu { selected });
                    Some(Action::Noop)
                }
                KeyCode::Down | KeyCode::Char('s') => {
                    selected = (selected + 1).min(1);
                    self.dialog = Some(ModuleDialog::AddMenu { selected });
                    Some(Action::Noop)
                }
                KeyCode::Enter => match selected {
                    0 => Some(Action::OpenModuleBrowser),
                    _ => Some(Action::OpenRemoteNodes),
                },
                _ => {
                    self.dialog = Some(ModuleDialog::AddMenu { selected });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::RemoteNodes(mut state) => {
                let (action, close) = remote_nodes_key(&mut state, key, hotkeys);
                if !close {
                    self.dialog = Some(ModuleDialog::RemoteNodes(state));
                }
                action
            }
            ModuleDialog::Autostart { module, enable } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    Some(Action::SetAutostart(module, enable))
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => Some(Action::Noop),
                _ => {
                    // Any other key is consumed but keeps the dialog open.
                    self.dialog = Some(ModuleDialog::Autostart { module, enable });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::LiveOnly { module, enable } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    Some(Action::SetLiveOnly(module, enable))
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => Some(Action::Noop),
                _ => {
                    // Any other key is consumed but keeps the dialog open.
                    self.dialog = Some(ModuleDialog::LiveOnly { module, enable });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::Price { module, mut input } => match key.code {
                KeyCode::Enter => Some(Action::SetModulePrice(module, input)),
                KeyCode::Esc => Some(Action::Noop),
                KeyCode::Backspace => {
                    input.pop();
                    self.dialog = Some(ModuleDialog::Price { module, input });
                    Some(Action::Noop)
                }
                KeyCode::Char(c) if c.is_ascii_digit() && input.chars().count() < 9 => {
                    input.push(c);
                    self.dialog = Some(ModuleDialog::Price { module, input });
                    Some(Action::Noop)
                }
                _ => {
                    self.dialog = Some(ModuleDialog::Price { module, input });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::Rank { module, mut input } => match key.code {
                KeyCode::Enter => Some(Action::SetModuleRank(module, input)),
                KeyCode::Esc => Some(Action::Noop),
                KeyCode::Backspace => {
                    input.pop();
                    self.dialog = Some(ModuleDialog::Rank { module, input });
                    Some(Action::Noop)
                }
                KeyCode::Char(c)
                    if (c.is_ascii_digit() || c == '.') && input.chars().count() < 6 =>
                {
                    input.push(c);
                    self.dialog = Some(ModuleDialog::Rank { module, input });
                    Some(Action::Noop)
                }
                _ => {
                    self.dialog = Some(ModuleDialog::Rank { module, input });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::Authority {
                module,
                tiers,
                mut selected,
            } => match key.code {
                KeyCode::Enter => tiers
                    .get(selected)
                    .map(|tier| Action::SetModuleAuthority(module, tier.value))
                    .or(Some(Action::Noop)),
                KeyCode::Esc => Some(Action::Noop),
                KeyCode::Down | KeyCode::Char('s') => {
                    if !tiers.is_empty() {
                        selected = (selected + 1).min(tiers.len() - 1);
                    }
                    self.dialog = Some(ModuleDialog::Authority {
                        module,
                        tiers,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Up | KeyCode::Char('w') => {
                    selected = selected.saturating_sub(1);
                    self.dialog = Some(ModuleDialog::Authority {
                        module,
                        tiers,
                        selected,
                    });
                    Some(Action::Noop)
                }
                _ => {
                    self.dialog = Some(ModuleDialog::Authority {
                        module,
                        tiers,
                        selected,
                    });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::Profiles {
                profiles,
                active,
                module_names,
                mut selected,
            } => match key.code {
                KeyCode::Esc => Some(Action::Noop),
                KeyCode::Down | KeyCode::Char('j') => {
                    if !profiles.is_empty() {
                        selected = (selected + 1).min(profiles.len() - 1);
                    }
                    self.dialog = Some(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('w') => {
                    selected = selected.saturating_sub(1);
                    self.dialog = Some(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Enter => match profiles.get(selected) {
                    Some(profile) => {
                        // Reserved profiles are auto-selected by stream
                        // liveness; activating one returns to "auto".
                        let target = if profile.reserved {
                            "auto".to_string()
                        } else {
                            profile.name.clone()
                        };
                        Some(Action::SetProfileActive(target))
                    }
                    None => {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                        Some(Action::Noop)
                    }
                },
                KeyCode::Char('m') | KeyCode::Right => {
                    let Some(profile) = profiles.get(selected) else {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                        return Some(Action::Noop);
                    };
                    let checked = module_names
                        .iter()
                        .map(|name| profile.modules.contains(name))
                        .collect();
                    let name = profile.name.clone();
                    self.dialog = Some(ModuleDialog::ProfileMembership {
                        profile: name,
                        profiles,
                        active,
                        module_names,
                        checked,
                        selected: 0,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Char('n') => {
                    self.dialog = Some(ModuleDialog::ProfileName {
                        mode: ProfileNameMode::Create,
                        input: String::new(),
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Char('d') => {
                    let Some(profile) = profiles.get(selected) else {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                        return Some(Action::Noop);
                    };
                    if profile.reserved {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                    } else {
                        let name = profile.name.clone();
                        self.dialog = Some(ModuleDialog::ProfileDelete {
                            profile: name,
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                    }
                    Some(Action::Noop)
                }
                KeyCode::Char('r') => {
                    let Some(profile) = profiles.get(selected) else {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                        return Some(Action::Noop);
                    };
                    if profile.reserved {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                    } else {
                        let name = profile.name.clone();
                        self.dialog = Some(ModuleDialog::ProfileName {
                            mode: ProfileNameMode::Rename(name),
                            input: String::new(),
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                    }
                    Some(Action::Noop)
                }
                KeyCode::Char('s') => {
                    let Some(profile) = profiles.get(selected) else {
                        self.dialog = Some(ModuleDialog::Profiles {
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                        return Some(Action::Noop);
                    };
                    let abbr: String = if profile.abbr.is_empty() {
                        profile.name.chars().take(3).collect()
                    } else {
                        profile.abbr.clone()
                    };
                    self.dialog = Some(ModuleDialog::ProfileStyle {
                        profile: profile.name.clone(),
                        abbr,
                        color: profile.color.clone(),
                        focus: 0,
                        create: false,
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Char('a') | KeyCode::Char(' ') => {
                    match profiles.get(selected) {
                        Some(profile) => {
                            let target = if profile.reserved {
                                "auto".to_string()
                            } else {
                                profile.name.clone()
                            };
                            Some(Action::SetProfileActive(target))
                        }
                        None => {
                            self.dialog = Some(ModuleDialog::Profiles {
                                profiles,
                                active,
                                module_names,
                                selected,
                            });
                            Some(Action::Noop)
                        }
                    }
                }
                _ => {
                    self.dialog = Some(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::ProfileName {
                mode,
                mut input,
                profiles,
                active,
                module_names,
                selected,
            } => match key.code {
                KeyCode::Enter => {
                    let name = input.trim().to_string();
                    if name.is_empty() {
                        self.dialog = Some(ModuleDialog::ProfileName {
                            mode,
                            input,
                            profiles,
                            active,
                            module_names,
                            selected,
                        });
                        return Some(Action::Noop);
                    }
                    match &mode {
                        ProfileNameMode::Create => {
                            let abbr: String = name.chars().take(3).collect();
                            self.dialog = Some(ModuleDialog::ProfileStyle {
                                profile: name,
                                abbr,
                                color: random_hex_color(),
                                focus: 0,
                                create: true,
                                profiles,
                                active,
                                module_names,
                                selected,
                            });
                            Some(Action::Noop)
                        }
                        ProfileNameMode::Rename(from) => {
                            if name == *from {
                                self.dialog = Some(ModuleDialog::Profiles {
                                    profiles,
                                    active,
                                    module_names,
                                    selected,
                                });
                                Some(Action::Noop)
                            } else {
                                Some(Action::RenameProfile(from.clone(), name))
                            }
                        }
                    }
                }
                KeyCode::Esc => {
                    self.dialog = Some(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Backspace => {
                    input.pop();
                    self.dialog = Some(ModuleDialog::ProfileName {
                        mode,
                        input,
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Char(c) if !c.is_control() && input.chars().count() < 32 => {
                    input.push(c);
                    self.dialog = Some(ModuleDialog::ProfileName {
                        mode,
                        input,
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                _ => {
                    self.dialog = Some(ModuleDialog::ProfileName {
                        mode,
                        input,
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::ProfileStyle {
                profile,
                mut abbr,
                mut color,
                focus,
                create,
                profiles,
                active,
                module_names,
                selected,
            } => {
                let mut reopen = |dialog: ModuleDialog| {
                    self.dialog = Some(dialog);
                    Some(Action::Noop)
                };
                match key.code {
                    KeyCode::Esc => reopen(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected,
                    }),
                    KeyCode::Tab | KeyCode::BackTab => reopen(ModuleDialog::ProfileStyle {
                        profile,
                        abbr,
                        color,
                        focus: (focus + 1) % 2,
                        create,
                        profiles,
                        active,
                        module_names,
                        selected,
                    }),
                    KeyCode::Enter => {
                        let abbr = abbr.trim().to_string();
                        let color = color.trim().to_string();
                        let valid = !abbr.is_empty()
                            && (parse_hex_color(&color).is_some() || color.starts_with("rgb"));
                        if !valid {
                            reopen(ModuleDialog::ProfileStyle {
                                profile,
                                abbr,
                                color,
                                focus,
                                create,
                                profiles,
                                active,
                                module_names,
                                selected,
                            })
                        } else if create {
                            Some(Action::CreateProfile(profile, abbr, color))
                        } else {
                            Some(Action::SetProfileStyle(profile, abbr, color))
                        }
                    }
                    KeyCode::Backspace => {
                        if focus == 0 {
                            abbr.pop();
                        } else {
                            color.pop();
                        }
                        reopen(ModuleDialog::ProfileStyle {
                            profile,
                            abbr,
                            color,
                            focus,
                            create,
                            profiles,
                            active,
                            module_names,
                            selected,
                        })
                    }
                    KeyCode::Char(c) if !c.is_control() => {
                        if focus == 0 {
                            abbr.push(c);
                        } else {
                            color.push(c);
                        }
                        reopen(ModuleDialog::ProfileStyle {
                            profile,
                            abbr,
                            color,
                            focus,
                            create,
                            profiles,
                            active,
                            module_names,
                            selected,
                        })
                    }
                    _ => reopen(ModuleDialog::ProfileStyle {
                        profile,
                        abbr,
                        color,
                        focus,
                        create,
                        profiles,
                        active,
                        module_names,
                        selected,
                    }),
                }
            }
            ModuleDialog::ProfileDelete {
                profile,
                profiles,
                active,
                module_names,
                selected,
            } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    Some(Action::DeleteProfile(profile))
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.dialog = Some(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
                _ => {
                    self.dialog = Some(ModuleDialog::ProfileDelete {
                        profile,
                        profiles,
                        active,
                        module_names,
                        selected,
                    });
                    Some(Action::Noop)
                }
            },
            ModuleDialog::ProfileMembership {
                profile,
                profiles,
                active,
                module_names,
                mut checked,
                mut selected,
            } => match key.code {
                KeyCode::Enter => {
                    let modules = module_names
                        .iter()
                        .zip(checked.iter())
                        .filter(|(_, on)| **on)
                        .map(|(name, _)| name.clone())
                        .collect();
                    Some(Action::SetProfileModules(profile, modules))
                }
                KeyCode::Esc => {
                    let list_selected = profiles
                        .iter()
                        .position(|p| p.name == profile)
                        .unwrap_or(0);
                    self.dialog = Some(ModuleDialog::Profiles {
                        profiles,
                        active,
                        module_names,
                        selected: list_selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Char(' ') => {
                    if let Some(on) = checked.get_mut(selected) {
                        *on = !*on;
                    }
                    self.dialog = Some(ModuleDialog::ProfileMembership {
                        profile,
                        profiles,
                        active,
                        module_names,
                        checked,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Down | KeyCode::Char('s') => {
                    if !module_names.is_empty() {
                        selected = (selected + 1).min(module_names.len() - 1);
                    }
                    self.dialog = Some(ModuleDialog::ProfileMembership {
                        profile,
                        profiles,
                        active,
                        module_names,
                        checked,
                        selected,
                    });
                    Some(Action::Noop)
                }
                KeyCode::Up | KeyCode::Char('w') => {
                    selected = selected.saturating_sub(1);
                    self.dialog = Some(ModuleDialog::ProfileMembership {
                        profile,
                        profiles,
                        active,
                        module_names,
                        checked,
                        selected,
                    });
                    Some(Action::Noop)
                }
                _ => {
                    self.dialog = Some(ModuleDialog::ProfileMembership {
                        profile,
                        profiles,
                        active,
                        module_names,
                        checked,
                        selected,
                    });
                    Some(Action::Noop)
                }
            },
        }
    }

    fn open_autostart_dialog(&mut self, module: String, current: bool) {
        self.dialog = Some(ModuleDialog::Autostart {
            module,
            enable: !current,
        });
    }

    fn open_live_only_dialog(&mut self, module: String, current: bool) {
        self.dialog = Some(ModuleDialog::LiveOnly {
            module,
            enable: !current,
        });
    }

    fn open_price_dialog(&mut self, module: String, current: String) {
        self.dialog = Some(ModuleDialog::Price { module, input: current });
    }

    fn open_rank_dialog(&mut self, module: String, current: String) {
        self.dialog = Some(ModuleDialog::Rank { module, input: current });
    }

    fn open_authority_dialog(
        &mut self,
        module: String,
        current: u32,
        tiers: Vec<AuthorityTier>,
    ) {
        let selected = tiers
            .iter()
            .position(|t| t.value == current)
            .unwrap_or_else(|| tiers.iter().position(|t| t.value == 2).unwrap_or(0));
        self.dialog = Some(ModuleDialog::Authority {
            module,
            tiers,
            selected,
        });
    }

    fn open_profiles_dialog(
        &mut self,
        profiles: Vec<ProfileStatus>,
        active: String,
        module_names: Vec<String>,
    ) {
        let selected = profiles
            .iter()
            .position(|profile| profile.name == active)
            .unwrap_or(0);
        self.dialog = Some(ModuleDialog::Profiles {
            profiles,
            active,
            module_names,
            selected,
        });
    }

    fn open_db_manager_dialog(&mut self) {
        self.dialog = Some(ModuleDialog::Database {
            days_input: "30".to_string(),
            confirm: false,
        });
    }

    fn open_add_menu_dialog(&mut self) {
        self.dialog = Some(ModuleDialog::AddMenu { selected: 0 });
    }

    fn open_remote_nodes_dialog(&mut self) {
        self.dialog = Some(ModuleDialog::RemoteNodes(RemoteNodesState::new()));
    }

    fn wants_remote_nodes_poll(&self) -> bool {
        matches!(self.dialog, Some(ModuleDialog::RemoteNodes(_)))
    }

    fn apply_remote_node_list(&mut self, blob: &[u8]) {
        let Some(ModuleDialog::RemoteNodes(state)) = self.dialog.as_mut() else {
            return;
        };
        state.loaded = true;
        if let Some((nodes, pending)) = parse_remote_nodes_payload(blob) {
            state.nodes = nodes;
            state.pending = pending;
            state.clamp_selection();
            if let Some(pending_connect) = state.pending_connect.clone() {
                if let Some(node) = state
                    .nodes
                    .iter()
                    .find(|n| n.node_id == pending_connect.node_id)
                {
                    if let Some(modules) = node.available_modules.clone() {
                        open_remote_checklist(
                            state,
                            pending_connect.node_id,
                            pending_connect.system_name,
                            modules,
                        );
                    }
                }
            }
        } else {
            state.set_status("Could not read node list", true);
        }
    }

    fn apply_node_connect_result(&mut self, blob: &[u8]) {
        let Some(ModuleDialog::RemoteNodes(state)) = self.dialog.as_mut() else {
            return;
        };
        let Some(result) = parse_remote_connect_result(blob) else {
            state.set_status("Could not read connect response", true);
            return;
        };
        if !result.accepted {
            let message = if result.warning.is_empty() {
                "Connection was not accepted".to_string()
            } else {
                format!("Connection was not accepted: {}", result.warning)
            };
            state.set_status(message, true);
            return;
        }
        if result.node_id.trim().is_empty() {
            state.set_status("Connected, but the engine returned no node id", true);
            return;
        }
        match result.modules {
            Some(modules) => {
                open_remote_checklist(
                    state,
                    result.node_id,
                    result.system_name,
                    modules,
                );
            }
            None => {
                state.pending_connect = Some(PendingConnect {
                    node_id: result.node_id,
                    system_name: result.system_name,
                });
                state.set_status("Connected — loading remote modules...", false);
            }
        }
    }

    fn set_remote_node_status(&mut self, message: String, error: bool) {
        if let Some(ModuleDialog::RemoteNodes(state)) = self.dialog.as_mut() {
            state.set_status(message, error);
        }
    }

fn editor_key(&mut self, key: crossterm::event::KeyEvent, hotkeys: &HotkeyConfig) -> bool {
        if self.editing.is_none() {
            return false;
        }
        use crate::hotkeys::EditorAction;
        use crossterm::event::{KeyCode, KeyModifiers};
        let mut ed = self.editing.take().unwrap();

        if ed.confirm_save {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.editing = Some(ed);
                    self.save_editor();
                    return true;
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    // Discard changes: exit without saving.
                    self.editing = None;
                    return true;
                }
                KeyCode::Esc => {
                    // Cancel the confirmation, keep editing.
                    ed.confirm_save = false;
                    self.editing = Some(ed);
                    return true;
                }
                _ => {
                    self.editing = Some(ed);
                    return true;
                }
            }
        }

        // Edit mode: the hotkey map is bypassed entirely so j/k/Enter/arrows
        // are handled literally (a `j` types a `j`).
        if ed.edit_mode {
            if !ed.rows.is_empty() {
                let idx = ed.selected;
                let editable = ed.rows[idx].kind != RowKind::Group;
                match key.code {
                    KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                        // Shift+Enter inserts a newline (multi-line value).
                        if editable {
                            let row = &mut ed.rows[idx];
                            let mut chars: Vec<char> = row.value.chars().collect();
                            let pos = row.cursor.min(chars.len());
                            chars.insert(pos, '\n');
                            row.value = chars.into_iter().collect();
                            row.cursor = pos + 1;
                        }
                    }
                    KeyCode::Enter => {
                        // Finish editing. Clamp the cursor, and a "+" row still
                        // commits its pending input. Selection stays put.
                        if editable {
                            ed.rows[idx].cursor = ed.rows[idx].value.chars().count();
                            match ed.rows[idx].kind {
                                RowKind::AddMap => Self::commit_add_map(&mut ed.rows, idx),
                                RowKind::AddList => Self::commit_add_list(&mut ed.rows, idx),
                                _ => {}
                            }
                        }
                        ed.edit_mode = false;
                    }
                    KeyCode::Esc => {
                        // Stop editing but KEEP the value (no revert).
                        ed.edit_mode = false;
                    }
                    KeyCode::Left => {
                        if editable {
                            ed.rows[idx].cursor = ed.rows[idx].cursor.saturating_sub(1);
                        }
                    }
                    KeyCode::Right => {
                        if editable {
                            let row = &mut ed.rows[idx];
                            row.cursor = (row.cursor + 1).min(row.value.chars().count());
                        }
                    }
                    KeyCode::Up => {
                        if editable {
                            let row = &mut ed.rows[idx];
                            row.cursor = cursor_move_vertical(&row.value, row.cursor, -1);
                        }
                    }
                    KeyCode::Down => {
                        if editable {
                            let row = &mut ed.rows[idx];
                            row.cursor = cursor_move_vertical(&row.value, row.cursor, 1);
                        }
                    }
                    KeyCode::Backspace => {
                        if editable {
                            let empty = ed.rows[idx].value.is_empty();
                            let cursor = ed.rows[idx].cursor;
                            let is_scalar = ed.rows[idx].kind == RowKind::Scalar;
                            if empty && is_scalar && cursor == 0 {
                                // Backspace on an empty scalar still removes the
                                // row (map key / env var / array element).
                                Self::remove_scalar_row(&mut ed.rows, idx);
                                ed.selected = idx.min(ed.rows.len().saturating_sub(1));
                            } else {
                                let row = &mut ed.rows[idx];
                                let mut chars: Vec<char> = row.value.chars().collect();
                                let pos = row.cursor.min(chars.len());
                                if pos > 0 {
                                    chars.remove(pos - 1);
                                    row.value = chars.into_iter().collect();
                                    row.cursor = pos - 1;
                                }
                            }
                        }
                    }
                    KeyCode::Delete => {
                        if editable {
                            let row = &mut ed.rows[idx];
                            let mut chars: Vec<char> = row.value.chars().collect();
                            if row.cursor < chars.len() {
                                chars.remove(row.cursor);
                                row.value = chars.into_iter().collect();
                            }
                        }
                    }
                    KeyCode::Char(c)
                        if editable
                            && !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        let row = &mut ed.rows[idx];
                        let mut chars: Vec<char> = row.value.chars().collect();
                        let pos = row.cursor.min(chars.len());
                        chars.insert(pos, c);
                        row.value = chars.into_iter().collect();
                        row.cursor = pos + 1;
                    }
                    _ => {}
                }
            }
            self.editing = Some(ed);
            return true;
        }

        // Nav mode: the hotkey map decides what a key means.
        match hotkeys.editor_action(&key) {
            Some(EditorAction::SaveExit) => {
                ed.confirm_save = true;
                self.editing = Some(ed);
                true
            }
            Some(EditorAction::MoveDown) => {
                if !ed.rows.is_empty() {
                    ed.selected = (ed.selected + 1).min(ed.rows.len() - 1);
                }
                self.editing = Some(ed);
                true
            }
            Some(EditorAction::MoveUp) => {
                ed.selected = ed.selected.saturating_sub(1);
                self.editing = Some(ed);
                true
            }
            // The cursor is only drawn while editing, so ←/→ are no-ops here.
            Some(EditorAction::CursorLeft) | Some(EditorAction::CursorRight) => {
                self.editing = Some(ed);
                true
            }
            Some(EditorAction::Commit) => {
                // Enter STARTS editing a scalar / "+" row, at the end of the
                // value. A group has nothing to edit.
                if !ed.rows.is_empty() {
                    let idx = ed.selected;
                    if ed.rows[idx].kind != RowKind::Group {
                        ed.rows[idx].cursor = ed.rows[idx].value.chars().count();
                        ed.edit_mode = true;
                    }
                }
                self.editing = Some(ed);
                true
            }
            None => {
                // A printable key that is not a navigation binding does NOTHING
                // in nav mode: the operator must press Enter first.
                self.editing = Some(ed);
                true
            }
        }
    }

    fn editor_paste(&mut self, text: &str) -> bool {
        if self.editing.is_none() {
            return false;
        }
        let mut ed = self.editing.take().unwrap();
        // A paste is an edit: enter edit mode so the value stays live.
        ed.edit_mode = true;
        if !ed.rows.is_empty() {
            let row = &mut ed.rows[ed.selected];
            let mut chars: Vec<char> = row.value.chars().collect();
            let pos = row.cursor.min(chars.len());
            // splice inserts the WHOLE string at pos, in order. Inserting one
            // char at the same `pos` per iteration reverses the paste (each
            // char lands before the previous one): "https://" came out as
            // "//:sptth". A paste is one logical edit at the cursor.
            chars.splice(pos..pos, text.chars());
            row.value = chars.into_iter().collect();
            row.cursor = pos + text.chars().count();
        }
        self.editing = Some(ed);
        true
    }

    fn take_saved_module(&mut self) -> Option<String> {
        self.last_saved_module.take()
    }

    fn take_saved_engine(&mut self) -> Option<Vec<EngineRestartNote>> {
        self.last_saved_engine.take()
    }
}
#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use super::ModulesWindow;
    use crate::app::{ConfigTarget, Window};
    use crate::db::{GlobalStats, ModuleStatus, ProfileStatus};
    use crate::hotkeys::default_hotkeys;
    use crate::windows::module_columns::{Column, ColumnLayout};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::style::Color;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())
    }

    /// Stats whose modules carry explicit positions, so a render test can
    /// build a grouped layout other than the all-pre-process one.
    fn stats_with(pos: &[(&str, &str)]) -> GlobalStats {
        GlobalStats {
            module_entries: pos
                .iter()
                .map(|(name, position)| {
                    let mut m = module(name);
                    m.position = position.to_string();
                    m
                })
                .collect(),
            ..Default::default()
        }
    }

    /// `ModuleStatus` has no `Default`, and building one by hand in every test
    /// drowns the assertion in field names.
    pub(super) fn module(name: &str) -> ModuleStatus {
        ModuleStatus {
            name: name.to_string(),
            description: String::new(),
            status: "connected".to_string(),
            position: "preprocess".to_string(),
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

    /// Stats with `n` connected modules, all pre-process, so the grouped view
    /// has `n + 6` rows: the [ENGINE] header + engine row, the [ADAPTERS]
    /// header, the [PRE-PROCESS] header + `n` modules, and the [IN-PROCESS]
    /// and [POST-PROCESS] headers (always present, even when empty).
    pub(super) fn stats_with_modules(n: usize) -> crate::db::GlobalStats {
        crate::db::GlobalStats {
            module_entries: (0..n).map(|i| module(&format!("m{}", i))).collect(),
            ..Default::default()
        }
    }

    /// The window rendered to a plain string, for asserting on what is on
    /// screen rather than on the state that produced it.
    pub(super) fn render(win: &mut ModulesWindow, stats: &crate::db::GlobalStats, w: u16, h: u16) -> String {
        render_with(win, stats, w, h, &default_hotkeys())
    }

    /// Render into a real buffer with pending prompts, for tests that assert
    /// on cell styles (the plain-string helpers drop colour).
    pub(super) fn render_buffer_with_prompts(
        win: &mut ModulesWindow,
        stats: &crate::db::GlobalStats,
        w: u16,
        h: u16,
        prompts: &[crate::app::PendingPrompt],
    ) -> ratatui::buffer::Buffer {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
        win.render(Rect::new(0, 0, w, h), &mut buf, true, stats, &colors, &default_hotkeys(), prompts);
        buf
    }

    /// As [`render`], with an explicit key map: the running app loads
    /// `hotkey_config.json` on top of the defaults, so a test that asserts on
    /// the hint bar has to see the same bindings the operator does.
    pub(super) fn render_with(
        win: &mut ModulesWindow,
        stats: &crate::db::GlobalStats,
        w: u16,
        h: u16,
        hotkeys: &crate::hotkeys::HotkeyConfig,
    ) -> String {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
        win.render(Rect::new(0, 0, w, h), &mut buf, true, stats, &colors, hotkeys, &[]);
        let mut all = String::new();
        for y in 0..h {
            for x in 0..w {
                all.push_str(buf[(x, y)].symbol());
            }
            all.push('\n');
        }
        all
    }

    #[test]
    fn json_value_preserves_types() {
        assert_eq!(ModulesWindow::json_value("0.5", false), serde_json::json!(0.5));
        assert_eq!(ModulesWindow::json_value("123", false), serde_json::json!(123));
        assert_eq!(ModulesWindow::json_value("true", false), serde_json::json!(true));
        assert_eq!(ModulesWindow::json_value("hello world", false), serde_json::json!("hello world"));
    }

    #[test]
    fn module_editor_reads_install_fallback_and_saves_to_data_dir() {
        let root = std::env::temp_dir().join(format!("cockatiel-editor-data-{}", uuid::Uuid::now_v7()));
        let install = root.join("install");
        let data = root.join("data");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".env"), "TOKEN=install-secret\n").unwrap();
        std::fs::write(install.join("config.json"), r#"{"port":1234}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.open_module_config_editor_at("test-mod", &install, data.clone());
        assert!(w.in_editor());
        let ed = w.editing.as_ref().unwrap();
        assert_eq!(ed.dir, data, "saves must target the data dir");
        assert!(ed.rows.iter().any(|r| r.value == "install-secret"), "rows must fall back to the install .env");
        assert!(ed.rows.iter().any(|r| r.value == "1234"), "rows must fall back to the install config.json");

        w.save_editor();
        assert_eq!(std::fs::read_to_string(data.join(".env")).unwrap(), "TOKEN=install-secret\n");
        assert!(std::fs::read_to_string(data.join("config.json")).unwrap().contains("1234"));
        assert_eq!(std::fs::read_to_string(install.join(".env")).unwrap(), "TOKEN=install-secret\n");
        assert!(std::fs::read_to_string(install.join("config.json")).unwrap().contains("1234"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn editor_loads_nested_and_adds_rows() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-editor-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join(".env"), "K1=v1
SECRET=s3
").unwrap();
        std::fs::write(
            tmp.join("config.json"),
            r#"{"model":"mms","module_specific":{"servers":{"1543036894273732640":["ch1","ch2"]}}}"#,
        )
        .unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());
        assert!(w.in_editor());
        let hk = default_hotkeys();

        // Nested object expanded: servers.<guild>[0] and [1] are editable rows.
        fn path_str(rows: &[super::EditorRow]) -> Vec<String> {
            rows.iter()
                .map(|r| {
                    use super::Seg;
                    let mut s = String::new();
                    for seg in &r.path {
                        match seg {
                            Seg::Key(k) => {
                                if !s.is_empty() { s.push('.'); }
                                s.push_str(k);
                            }
                            Seg::Idx(i) => s.push_str(&format!("[{}]", i)),
                        }
                    }
                    s
                })
                .collect()
        }
        let rows = path_str(&w.editing.as_ref().unwrap().rows);
        assert!(rows.iter().any(|d| d == "module_specific.servers.1543036894273732640[0]"), "rows: {:?}", rows);
        assert!(rows.iter().any(|d| d == "module_specific.servers.1543036894273732640[1]"), "rows: {:?}", rows);
        // There is a "+ add item" (AddList) under the server's channel array.
        assert!(w.editing.as_ref().unwrap().rows.iter().any(|r| r.kind == super::RowKind::AddList), "no AddList row");

        // Find the first "+ add item" row and add a channel via Commit.
        let add_idx = w.editing.as_ref().unwrap().rows.iter().position(|r| r.kind == super::RowKind::AddList).unwrap();
        // Navigate to it.
        while w.editing.as_ref().unwrap().selected < add_idx {
            w.editor_key(key('s'), &hk);
        }
        // Enter edit mode, type a new channel, then Enter commits the "+" row.
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(w.editing.as_ref().unwrap().edit_mode, "Enter must start editing");
        for c in "ch3".chars() {
            w.editor_key(key(c), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(!w.editing.as_ref().unwrap().edit_mode, "Enter must finish editing");
        // The new element row exists now.
        let rows2 = path_str(&w.editing.as_ref().unwrap().rows);
        assert!(rows2.iter().any(|d| d.ends_with("[2]")), "rows2: {:?}", rows2);

        // Esc asks to confirm; y saves + exits.
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        assert!(w.in_editor(), "should still be editing until confirmed");
        assert!(w.editing.as_ref().unwrap().confirm_save, "confirm_save not set");
        w.editor_key(key('y'), &hk);
        assert!(!w.in_editor());

        let env = std::fs::read_to_string(tmp.join(".env")).unwrap();
        assert!(env.contains("K1=v1"), "env: {}", env);
        assert!(env.contains("SECRET=s3"), "env: {}", env);

        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap()).unwrap();
        assert_eq!(cfg["model"], "mms", "cfg: {}", cfg);
        assert_eq!(
            cfg["module_specific"]["servers"]["1543036894273732640"],
            serde_json::json!(["ch1", "ch2", "ch3"]),
            "cfg: {}",
            cfg
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn editor_loads_tui_style_top_level_config() {
        // The TUI's own config.json has top-level keys (launch_engine,
        // auto_start, terminal_emulator) with no module_specific wrapper. The
        // editor must show them as editable rows and save them back in place.
        let tmp = std::env::temp_dir().join(format!("cockatiel-tuicfg-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            tmp.join("config.json"),
            r#"{"launch_engine": true, "auto_start": false, "terminal_emulator": ""}"#,
        )
        .unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Tui, "tui", tmp.clone());
        assert!(w.in_editor());

        // Every top-level key is an editable scalar row.
        let rows = w.editing.as_ref().unwrap().rows.clone();
        let keys: Vec<String> = rows
            .iter()
            .filter(|r| r.kind == super::RowKind::Scalar && r.source == "json")
            .filter_map(|r| match r.path.last() {
                Some(super::Seg::Key(k)) => Some(k.clone()),
                _ => None,
            })
            .collect();
        assert!(keys.contains(&"launch_engine".to_string()), "keys: {:?}", keys);
        assert!(keys.contains(&"auto_start".to_string()), "keys: {:?}", keys);
        assert!(keys.contains(&"terminal_emulator".to_string()), "keys: {:?}", keys);

        let _ = std::fs::remove_dir_all(&tmp);
    }
    /// The reported bug: on a narrow window the tail of the hotkey bar was
    /// clipped away, so hints only reappeared when the terminal was fullscreened.
    /// Render the same window at two widths and assert nothing is lost.
    ///
    /// Driven with a MODULE row selected, because the bar narrows to the
    /// selected row and this is the set with the most to wrap.
    /// `the_engine_row_offers_only_engine_actions` covers the narrowed bar.
    #[test]
    fn hotkey_bar_wraps_instead_of_clipping_in_a_narrow_window() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let render_to_string = |w: u16, h: u16| -> String {
            let mut win = ModulesWindow::new();
            // The first module row: index 4 in the grouped view
            // ([ENGINE] header, engine, [ADAPTERS], [PRE-PROCESS], m0), so the
            // per-module hint set is on show.
            win.selected = 4;
            let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
            let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
            let stats = stats_with_modules(2);
            let hk = default_hotkeys();
            win.render(Rect::new(0, 0, w, h), &mut buf, true, &stats, &colors, &hk, &[]);
            let mut all = String::new();
            for y in 0..h {
                for x in 0..w {
                    all.push_str(buf[(x, y)].symbol());
                }
                all.push('\n');
            }
            all
        };

        let wide = render_to_string(200, 40);
        let narrow = render_to_string(46, 40);

        // Every hint the bar contains must be visible at BOTH widths.
        let bar = default_hotkeys().format_window_selected(
            "modules",
            &["add", "test", "profiles", "copy", "del"],
            &[],
        );
        let mut hints: Vec<String> = bar
            .split(", ")
            .filter(|s| !s.is_empty())
            .map(|s| s.trim().to_string())
            .collect();
        let popout_hint = default_hotkeys().format_global_actions(&["popout"]);
        assert_eq!(popout_hint, "popout:[ctrl+t]");
        hints.push(popout_hint);
        hints.push("edit:[enter]".to_string());
        assert!(hints.len() >= 5, "expected a populated bar, got {:?}", bar);
        for hint in &hints {
            assert!(wide.contains(hint.as_str()), "wide render lost {:?}", hint);
            assert!(
                narrow.contains(hint.as_str()),
                "narrow render lost {:?} — the bar clipped instead of wrapping:\n{}",
                hint,
                narrow
            );
        }
        // And the narrow render genuinely had to wrap rather than fit.
        assert_ne!(
            narrow.lines().filter(|l| l.contains(":[")).count(),
            0,
            "expected hint rows in the narrow render"
        );
    }

    /// The engine link decides whether a pause is even meaningful, so the
    /// indicator is a three-way rule, not a two-way one. Asserted both as the
    /// pure rule and through the real renderer, because a renderer's `if` can
    /// drift from the function it is supposed to be calling.
    #[test]
    fn the_engine_badge_prefers_blocked_over_paused_and_words_the_recovery() {
        use super::engine_badge;
        // Not connected → no badge, whatever else is true.
        assert_eq!(engine_badge(false, true, Some("user_db"), true, true), None);
        // Dark half of the blink → hidden.
        assert_eq!(engine_badge(true, true, Some("user_db"), true, false), None);
        // Blocked outranks paused, and the wording tracks the deferred intent.
        assert_eq!(
            engine_badge(true, true, Some("user_db"), true, true).as_deref(),
            Some("BLOCKED (will resume on clear)")
        );
        assert_eq!(
            engine_badge(true, true, Some("timeline_db"), false, true).as_deref(),
            Some("BLOCKED (will stay paused after clear)")
        );
        // A blocked engine that is not "paused" still shows BLOCKED.
        assert_eq!(
            engine_badge(true, false, Some("timeline_db"), false, true).as_deref(),
            Some("BLOCKED (will stay paused after clear)")
        );
        // No block → the plain pause badge.
        assert_eq!(
            engine_badge(true, true, None, false, true).as_deref(),
            Some("PAUSED")
        );
        // Running and unblocked → nothing.
        assert_eq!(engine_badge(true, false, None, false, true), None);
    }

    #[test]
    fn the_indicator_flashes_only_while_connected_and_paused() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let render = |engine_status: &str, paused: bool, tick: u32| -> String {
            let mut win = ModulesWindow::new();
            let (w, h) = (120u16, 40u16);
            let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
            let stats = crate::db::GlobalStats {
                engine_status: engine_status.to_string(),
                pipeline_paused: paused,
                // Phase 0 is the visible half of the flash (see AppState::PAUSE_FLASH_TICKS).
                pause_flash_tick: tick,
                ..Default::default()
            };
            let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
            win.render(
                Rect::new(0, 0, w, h),
                &mut buf,
                true,
                &stats,
                &colors,
                &default_hotkeys(),
                &[],
            );
            let mut all = String::new();
            for y in 0..h {
                for x in 0..w {
                    all.push_str(buf[(x, y)].symbol());
                }
                all.push('\n');
            }
            all
        };
        let visible_tick = 0u32;
        let dark_tick = crate::app::AppState::PAUSE_FLASH_TICKS;

        let paused = render("connected", true, visible_tick);
        assert!(paused.contains("PAUSED"), "connected+paused must show PAUSED:\n{}", paused);
        // Next to the engine status on the same row, and in the same warning
        // colour family the NEAR-LIMIT row uses.
        let row = paused.lines().find(|l| l.contains("PAUSED")).expect("paused row");
        assert!(
            row.contains("cockatiel-engine") && row.contains("connected"),
            "indicator not beside the engine status: {:?}",
            row
        );

        assert!(
            !render("connected", true, dark_tick).contains("PAUSED"),
            "the flash's dark phase must clear the indicator"
        );
        let running = render("connected", false, visible_tick);
        assert!(running.contains("cockatiel-engine"), "baseline render: {}", running);
        assert!(!running.contains("PAUSED"), "connected+running must not show PAUSED:\n{}", running);

        let gone = render("disconnected", true, visible_tick);
        assert!(!gone.contains("PAUSED"), "disconnected+paused must not show PAUSED:\n{}", gone);
    }

    #[test]
    fn render_shows_tree_masking_and_pluses() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-render-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join(".env"), "DISCORD_BOT_TOKEN=sekret123\n").unwrap();
        std::fs::write(
            tmp.join("config.json"),
            r#"{"model":"mms","module_specific":{"servers":{"1543036894273732640":["ch1","ch2"]}}}"#,
        )
        .unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());

        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        let mut buf = Buffer::empty(Rect::new(0, 0, 120, 60));
        let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
        let stats = crate::db::GlobalStats::default();
        let hk = default_hotkeys();
        w.render(Rect::new(0, 0, 120, 60), &mut buf, true, &stats, &colors, &hk, &[]);

        let mut all = String::new();
        for y in 0..60u16 {
            for x in 0..120u16 {
                all.push_str(buf[(x, y)].symbol());
            }
            all.push('\n');
        }
        assert!(all.contains(".env (secrets"), "no env header");
        assert!(all.contains("*****"), "env value not masked: {}", all);
        assert!(all.contains("DISCORD_BOT_TOKEN"), "env key missing: {}", all);
        assert!(all.contains("model : mms"), "json value not visible: {}", all);
        assert!(all.contains("1543036894273732640"), "nested key missing: {}", all);
        assert!(all.contains('+'), "no add rows: {}", all);
        assert!(all.contains('\u{2502}'), "no tree lines: {}", all);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn render_shows_column_headers_above_the_list() {
        let mut w = ModulesWindow::new();
        let stats = stats_with_modules(2);
        let screen = render(&mut w, &stats, 120, 30);
        for label in [
            "MODULE", "STATUS", "TIME", "CONTACT", "PING", "RAM", "ROLE", "RANK", "COST",
            "SEMVER", "GIT",
        ] {
            assert!(screen.contains(label), "missing column header {label:?}:\n{screen}");
        }
        // The header sits ABOVE the first group header, so it reads as a table.
        let header = screen.find("MODULE").expect("MODULE header");
        let engine = screen.find("[ENGINE]").expect("[ENGINE] header");
        assert!(header < engine, "column header must precede the list:\n{screen}");
    }

    #[test]
    fn module_and_engine_rows_render_version_and_git_columns() {
        let mut stats = stats_with(&[("m0", "preprocess"), ("m1", "preprocess")]);
        stats.engine_status = "connected".to_string();
        stats.engine_version = "3.4.5".to_string();
        stats.engine_git_commit = "cafe123".to_string();
        stats.pipeline_paused = true;
        stats.module_entries[0].version = "1.0.0".to_string();
        stats.module_entries[0].git_commit = "deadbee".to_string();

        let screen = render(&mut ModulesWindow::new(), &stats, 140, 40);
        for expected in ["1.0.0", "deadbee", "3.4.5", "cafe123"] {
            assert!(screen.contains(expected), "missing {expected:?}:\n{screen}");
        }
        // The PAUSED badge shares the row with the engine's version cells and
        // must not erase them.
        let engine_row = screen
            .lines()
            .find(|l| l.contains("cockatiel-engine"))
            .expect("the engine row");
        assert!(engine_row.contains("PAUSED"), "{engine_row:?}");
        assert!(engine_row.contains("3.4.5"), "{engine_row:?}");
        assert!(engine_row.contains("cafe123"), "{engine_row:?}");
    }

    #[test]
    fn missing_version_and_git_render_blank_cells() {
        let mut stats = stats_with(&[("m0", "preprocess")]);
        stats.engine_status = "connected".to_string();
        let width = 140u16;
        let screen = render(&mut ModulesWindow::new(), &stats, width, 40);
        let layout = layout_with_prompts(&stats, &[], width);
        let row = screen
            .lines()
            .find(|l| l.contains("m0"))
            .expect("the module row");
        let cell_at = |column: &Column| -> String {
            row.chars()
                .skip(1 + layout.x(column))
                .take(layout.width(column))
                .collect()
        };
        assert!(cell_at(&Column::Semver).trim().is_empty(), "{row:?}");
        assert!(cell_at(&Column::Git).trim().is_empty(), "{row:?}");
    }

    #[test]
    fn format_ping_shows_ms_for_positive_values_and_dash_otherwise() {
        assert_eq!(super::format_ping(Some(42)), "42ms");
        assert_eq!(super::format_ping(Some(1)), "1ms");
        assert_eq!(super::format_ping(Some(0)), "-");
        assert_eq!(super::format_ping(None), "-");
    }

    #[test]
    fn ping_column_sits_right_of_contact_and_renders_ms_or_dash() {
        let mut stats = stats_with(&[("remote", "preprocess"), ("offline", "preprocess")]);
        stats.engine_status = "connected".to_string();
        stats.module_entries[0].ping_ms = Some(42);
        stats.module_entries[1].ping_ms = None;
        let width = 140u16;
        let screen = render(&mut ModulesWindow::new(), &stats, width, 40);
        let layout = layout_with_prompts(&stats, &[], width);

        assert!(
            layout.x(&Column::Ping) > layout.x(&Column::LastContact),
            "PING must sit immediately right of CONTACT"
        );
        assert_eq!(
            layout.x(&Column::Ping),
            layout.x(&Column::LastContact) + layout.width(&Column::LastContact) + 1,
            "PING must be adjacent to CONTACT"
        );

        let cell = |name: &str| -> String {
            let row = screen
                .lines()
                .find(|l| l.contains(name))
                .unwrap_or_else(|| panic!("row for {name:?} missing:\n{screen}"));
            row.chars()
                .skip(1 + layout.x(&Column::Ping))
                .take(layout.width(&Column::Ping))
                .collect()
        };
        assert_eq!(cell("remote").trim(), "42ms");
        assert_eq!(cell("offline").trim(), "-");
        assert_eq!(cell("cockatiel-engine").trim(), "-");

        // The header row carries PING above the values.
        let header = screen
            .lines()
            .find(|l| l.contains("MODULE") && l.contains("PING"))
            .unwrap_or_else(|| panic!("header missing PING:\n{screen}"));
        assert!(header.contains("CONTACT") && header.find("CONTACT") < header.find("PING"));
    }

    #[test]
    fn ping_column_participates_in_collapse_resize_and_mouse_hit_testing() {
        let stats = stats_with(&[("m0", "preprocess")]);
        let width = 140u16;
        let mut w = ModulesWindow::new();
        let _ = render(&mut w, &stats, width, 40);
        let layout = layout_with_prompts(&stats, &[], width);
        let header = w.header_rect.expect("rendered header rect");
        let x = header.x + layout.x(&Column::Ping) as u16;
        assert_eq!(
            w.column_at(x),
            Some(Column::Ping),
            "mouse hit test must find PING at its rendered offset"
        );

        let before = w.last_columns.as_ref().unwrap().width(&Column::Ping);
        w.resize_column(Column::Ping, true);
        assert_eq!(w.column_widths.get(&Column::Ping), Some(&(before + 1)));

        w.toggle_collapse(Column::Ping);
        let screen = render(&mut w, &stats, width, 40);
        let header_line = screen
            .lines()
            .find(|l| l.contains("MODULE"))
            .expect("column header line")
            .to_string();
        let collapsed: String = header_line
            .chars()
            .skip(1 + w.last_columns.as_ref().unwrap().x(&Column::Ping))
            .take(2)
            .collect();
        assert_eq!(collapsed, "P*", "collapsed PING header: {header_line:?}");
    }

    #[test]
    fn last_contact_formats_compact_elapsed_units_and_missing_values() {
        let now = 100_000_000i64;
        assert_eq!(super::format_last_contact(Some(now), Some(now)), "0s");
        assert_eq!(super::format_last_contact(Some(now), Some(now - 42_000)), "42s");
        assert_eq!(super::format_last_contact(Some(now), Some(now - 5 * 60_000)), "5m");
        assert_eq!(super::format_last_contact(Some(now), Some(now - 3 * 3_600_000)), "3h");
        assert_eq!(super::format_last_contact(Some(now), Some(now - 2 * 86_400_000)), "2d");
        // A future timestamp clamps to zero rather than showing a negative.
        assert_eq!(super::format_last_contact(Some(now), Some(now + 5_000)), "0s");
        assert_eq!(super::format_last_contact(None, Some(now)), "—");
        assert_eq!(super::format_last_contact(Some(now), None), "—");
    }

    #[test]
    fn an_unfocused_window_masks_contact_only_when_refresh_is_disabled() {
        let now = 100_000_000i64;
        let seen = now - 5_000;
        // Live when focused, regardless of the toggle.
        assert_eq!(super::last_contact_cell(true, true, Some(now), Some(seen)), "5s");
        assert_eq!(super::last_contact_cell(false, true, Some(now), Some(seen)), "5s");
        // Unfocused: live only when the toggle is on.
        assert_eq!(super::last_contact_cell(true, false, Some(now), Some(seen)), "5s");
        assert_eq!(super::last_contact_cell(false, false, Some(now), Some(seen)), "…");
    }

    #[test]
    fn format_ram_rounds_mb_below_a_gib_and_uses_one_decimal_gb_above() {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        assert_eq!(super::format_ram(None), "");
        assert_eq!(super::format_ram(Some(0)), "0 MB");
        assert_eq!(super::format_ram(Some(MIB / 4)), "0 MB");
        assert_eq!(super::format_ram(Some(MIB * 3 / 2)), "2 MB");
        assert_eq!(super::format_ram(Some(1023 * MIB)), "1023 MB");
        assert_eq!(super::format_ram(Some(GIB)), "1.0 GB");
        assert_eq!(super::format_ram(Some(GIB + GIB / 2)), "1.5 GB");
    }

    #[test]
    fn the_ram_column_shows_self_reported_local_fallback_and_unknown() {
        const MIB: u64 = 1024 * 1024;
        let mut state = crate::app::AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            default_hotkeys(),
        );
        state.stats = stats_with(&[
            ("self", "preprocess"),
            ("local", "preprocess"),
            ("remote", "preprocess"),
        ]);
        // The engine's self-report wins; the local sample only fills the gap.
        state.stats.module_entries[0].ram_bytes = Some(512 * MIB);
        state
            .module_ram
            .lock()
            .unwrap()
            .insert("local".to_string(), 256 * MIB);
        crate::app::apply_module_ram(&mut state);

        let width = 140u16;
        let screen = render(&mut ModulesWindow::new(), &state.stats, width, 40);
        let layout = layout_with_prompts(&state.stats, &[], width);
        let cell = |name: &str| -> String {
            let row = screen
                .lines()
                .find(|l| l.contains(name))
                .unwrap_or_else(|| panic!("row for {name:?} missing:\n{screen}"));
            row.chars()
                .skip(1 + layout.x(&Column::Ram))
                .take(layout.width(&Column::Ram))
                .collect()
        };
        assert_eq!(cell("self").trim(), "512 MB");
        assert_eq!(cell("local").trim(), "256 MB");
        assert_eq!(cell("remote").trim(), "");
    }

    #[test]
    fn the_engine_row_shows_the_locally_sampled_rss() {
        const MIB: u64 = 1024 * 1024;
        let width = 140u16;
        let mut stats = stats_with(&[("m0", "preprocess")]);
        stats.engine_ram_bytes = Some(300 * MIB);

        let cell = |stats: &GlobalStats| -> String {
            let layout = layout_with_prompts(stats, &[], width);
            let screen = render(&mut ModulesWindow::new(), stats, width, 40);
            let row = screen
                .lines()
                .find(|l| l.contains("cockatiel-engine"))
                .unwrap_or_else(|| panic!("engine row missing:\n{screen}"));
            row.chars()
                .skip(1 + layout.x(&Column::Ram))
                .take(layout.width(&Column::Ram))
                .collect()
        };
        assert_eq!(cell(&stats).trim(), "300 MB");

        stats.engine_ram_bytes = None;
        assert_eq!(cell(&stats).trim(), "");
    }

    fn prompt_from(origin: &str) -> crate::app::PendingPrompt {
        crate::app::PendingPrompt {
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
            prompt: cockatiel_client::proto::Prompt {
                origin: origin.to_string(),
                ..Default::default()
            },
            text_input: String::new(),
            form_values: Vec::new(),
            form_focus: 0,
        }
    }

    fn row_y(buf: &ratatui::buffer::Buffer, needle: &str) -> u16 {
        (buf.area.y..buf.area.y + buf.area.height)
            .find(|&y| {
                (buf.area.x..buf.area.x + buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .contains(needle)
            })
            .unwrap_or_else(|| panic!("row containing {needle:?} not found"))
    }

    /// The screen row whose MODULE cell is exactly `name`, avoiding false
    /// matches in headers and hint text.
    fn module_row_y(buf: &ratatui::buffer::Buffer, layout: &ColumnLayout, name: &str) -> u16 {
        let start = 1 + layout.x(&Column::Module);
        let end = start + layout.width(&Column::Module);
        (buf.area.y..buf.area.y + buf.area.height)
            .find(|&y| {
                let cell: String = (start..end)
                    .map(|x| buf[(x as u16, y)].symbol())
                    .collect();
                cell.trim_end() == name
            })
            .unwrap_or_else(|| panic!("row for module {name:?} not found"))
    }

    fn layout_with_prompts(
        stats: &GlobalStats,
        prompts: &[crate::app::PendingPrompt],
        width: u16,
    ) -> ColumnLayout {
        let waiting: std::collections::HashSet<&str> =
            prompts.iter().map(|p| p.prompt.origin.as_str()).collect();
        let natural = super::natural_column_widths(stats, &waiting);
        ColumnLayout::new(
            width.saturating_sub(3) as usize,
            super::ordered_columns(&super::Column::fixed_all(), stats),
            &natural,
            &super::ColumnOverrides::default(),
        )
    }

    fn bg_at(buf: &ratatui::buffer::Buffer, x: usize, y: u16) -> Color {
        buf[(x as u16, y)].bg
    }

    #[test]
    fn a_waiting_module_row_blinks_at_one_hz_and_gaps_share_the_band() {
        let stats = stats_with(&[("wait", "preprocess"), ("idle", "preprocess")]);
        let prompts = [prompt_from("wait")];
        let (width, height) = (140u16, 40u16);
        let layout = layout_with_prompts(&stats, &prompts, width);
        let gap_x = 1 + layout.x(&Column::Status) - 1;

        let on = super::tests::render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &stats,
            width,
            height,
            &prompts,
        );
        let wait_y = module_row_y(&on, &layout, "wait");
        let idle_y = module_row_y(&on, &layout, "idle");
        for x in [
            1 + layout.x(&Column::Module),
            1 + layout.x(&Column::Status),
            gap_x,
            1 + layout.x(&Column::Semver),
        ] {
            assert_eq!(
                bg_at(&on, x, wait_y),
                Color::DarkGray,
                "the waiting row's cell at x={x} must be lit"
            );
        }
        assert_ne!(
            bg_at(&on, 1 + layout.x(&Column::Module), idle_y),
            Color::DarkGray,
            "a non-waiting row must not blink"
        );
    }

    #[test]
    fn the_prompt_blink_phase_controls_the_band_and_stops_when_resolved() {
        let stats = stats_with(&[("wait", "preprocess"), ("other", "preprocess")]);
        let prompts = [prompt_from("wait")];
        let (width, height) = (140u16, 40u16);
        let layout = layout_with_prompts(&stats, &prompts, width);
        let module_x = 1 + layout.x(&Column::Module);

        let mut dark_stats = stats.clone();
        dark_stats.pause_flash_tick = crate::app::AppState::PROMPT_FLASH_TICKS;
        let dark = super::tests::render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &dark_stats,
            width,
            height,
            &prompts,
        );
        let wait_y = module_row_y(&dark, &layout, "wait");
        assert_ne!(bg_at(&dark, module_x, wait_y), Color::DarkGray);

        let resolved = super::tests::render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &stats,
            width,
            height,
            &[],
        );
        let wait_y = module_row_y(&resolved, &layout, "wait");
        assert_ne!(bg_at(&resolved, module_x, wait_y), Color::DarkGray);
    }

    #[test]
    fn two_waiting_modules_blink_together() {
        let stats = stats_with(&[("a", "preprocess"), ("b", "preprocess")]);
        let prompts = [prompt_from("a"), prompt_from("b")];
        let (width, height) = (140u16, 40u16);
        let layout = layout_with_prompts(&stats, &prompts, width);
        let buf = super::tests::render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &stats,
            width,
            height,
            &prompts,
        );
        for name in ["a", "b"] {
            let y = module_row_y(&buf, &layout, name);
            assert_eq!(
                bg_at(&buf, 1 + layout.x(&Column::Module), y),
                Color::DarkGray,
                "{name} did not blink with the other waiting module"
            );
        }
    }

    #[test]
    fn a_selected_waiting_row_stays_cyan_and_its_status_stays_legible() {
        let stats = stats_with(&[("wait", "preprocess")]);
        let prompts = [prompt_from("wait")];
        let (width, height) = (140u16, 40u16);
        let layout = layout_with_prompts(&stats, &prompts, width);
        let status_x = 1 + layout.x(&Column::Status);
        let module_row = super::grouped_rows(&stats)
            .iter()
            .position(|r| r.kind == super::EntryKind::Module(0))
            .expect("module row");

        for tick in [0, crate::app::AppState::PROMPT_FLASH_TICKS] {
            let mut win = ModulesWindow::new();
            win.selected = module_row;
            let mut tick_stats = stats.clone();
            tick_stats.pause_flash_tick = tick;
            let buf = super::tests::render_buffer_with_prompts(
                &mut win,
                &tick_stats,
                width,
                height,
                &prompts,
            );
            let y = row_y(&buf, "waiting for prompt");
            let mut checked = false;
            for x in status_x..status_x + layout.width(&Column::Status) {
                let cell = &buf[(x as u16, y)];
                assert_eq!(cell.bg, Color::Cyan, "selection must survive the blink");
                if cell.symbol() != " " {
                    assert_ne!(cell.fg, cell.bg, "status text is invisible: {cell:?}");
                    checked = true;
                }
            }
            assert!(checked, "no status glyph found in the selected row");
        }
    }

    #[test]
    fn the_engine_row_never_blinks_for_a_non_module_prompt_origin() {
        let stats = stats_with(&[("m0", "preprocess")]);
        let prompts = [prompt_from("engine-helper")];
        let (width, height) = (140u16, 40u16);
        let buf = super::tests::render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &stats,
            width,
            height,
            &prompts,
        );
        let y = row_y(&buf, "cockatiel-engine");
        let strip_x = width - 2;
        for x in 0..width {
            // The minimap's thumb legitimately shares the row; it is not the
            // engine row blinking.
            if x == strip_x {
                continue;
            }
            assert_ne!(
                buf[(x, y)].bg,
                Color::DarkGray,
                "the engine row blinked at x={x}"
            );
        }
    }

    fn dialog_key(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
        crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::empty())
    }

    #[test]
    fn profile_columns_fall_back_to_module_styles() {
        let mut stats = stats_with_modules(1);
        stats.profiles.clear();
        stats.module_entries[0]
            .profile_styles
            .insert("gaming".to_string(), ("gam".to_string(), "#123456".to_string()));
        stats.module_entries[0]
            .profile_styles
            .insert("not_live".to_string(), ("off".to_string(), "#1e3a8a".to_string()));
        stats.active_profile = "not_live".to_string();
        let columns = super::profile_columns(&stats);
        let names: Vec<&str> = columns
            .iter()
            .filter_map(|c| match c {
                Column::Profile(p) => Some(p.name.as_str()),
                _ => None,
            })
            .collect();
        assert!(names.contains(&"gaming"), "fallback must include gaming");
        assert!(names.contains(&"not_live"), "fallback must include not_live");
        assert_eq!(names[0], "not_live", "reserved profile sorts first");
    }

    #[test]
    fn each_profile_becomes_its_own_column_after_ram() {
        let mut stats = stats_with_modules(1);
        stats.profiles = vec![
            profile("not_live", true, &["m0"]),
            profile("gaming", false, &[]),
        ];
        let columns = super::ordered_columns(&Column::fixed_all(), &stats);
        let ram = columns.iter().position(|c| c == &Column::Ram).unwrap();
        assert_eq!(
            columns[ram + 1],
            Column::Profile(super::ProfileColumn {
                name: "not_live".to_string(),
                label: "not".to_string(),
            })
        );
        assert_eq!(columns[ram + 2].header(), "gam");
        assert_eq!(columns[ram + 3], Column::LiveOnly);
    }

    fn profile(name: &str, reserved: bool, modules: &[&str]) -> ProfileStatus {
        ProfileStatus {
            name: name.to_string(),
            reserved,
            abbr: name.chars().take(3).collect(),
            color: "#888888".to_string(),
            modules: modules.iter().map(|m| m.to_string()).collect(),
        }
    }

    fn profile_actions() -> (Vec<ProfileStatus>, Vec<String>) {
        (
            vec![
                profile("not_live", true, &["a"]),
                profile("currently_live", true, &["a", "b"]),
                profile("gaming", false, &["b"]),
            ],
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
        )
    }

    #[test]
    fn profiles_dialog_activates_a_custom_profile_and_auto_for_reserved() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "currently_live".to_string(), modules);
        assert!(w.in_dialog());
        // The active profile is selected on open; `a` then maps a reserved
        // profile to "auto".
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Char('a'))),
            Some(Action::SetProfileActive("auto".to_string()))
        );

        // Move down to the custom profile and activate it by name.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "currently_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Down));
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Char('a'))),
            Some(Action::SetProfileActive("gaming".to_string()))
        );
    }

    #[test]
    fn profiles_dialog_refuses_delete_and_rename_on_reserved_profiles() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        // Reserved: `d`/`r` keep the list open instead of opening a sub-dialog.
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Char('d'))), Some(Action::Noop));
        assert!(w.in_dialog());
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Char('r'))), Some(Action::Noop));
        assert!(w.in_dialog());

        // A custom profile can be deleted.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Down));
        w.dialog_key(dialog_key(KeyCode::Down));
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Char('d'))),
            Some(Action::Noop)
        );
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Char('y'))),
            Some(Action::DeleteProfile("gaming".to_string()))
        );
    }

    #[test]
    fn profiles_dialog_creates_a_profile_from_typed_input() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Char('n')));
        for c in "podcast".chars() {
            w.dialog_key(dialog_key(KeyCode::Char(c)));
        }
        // Entering the name moves to the style step, prefilled with the
        // name's first three letters and a generated colour.
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Enter)), Some(Action::Noop));
        assert!(w.in_dialog());
        match w.dialog_key(dialog_key(KeyCode::Enter)) {
            Some(Action::CreateProfile(name, abbr, color)) => {
                assert_eq!(name, "podcast");
                assert_eq!(abbr, "pod");
                assert_eq!(color.len(), 7);
                assert!(color.starts_with('#'));
            }
            other => panic!("expected CreateProfile, got {other:?}"),
        }

        // An empty name does not submit.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Char('n')));
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Enter)), Some(Action::Noop));
        assert!(w.in_dialog());
    }

    #[test]
    fn profiles_dialog_edits_style_for_the_selected_profile() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Down));
        w.dialog_key(dialog_key(KeyCode::Down));
        // `s` opens the style editor prefilled with the selected profile.
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Char('s'))), Some(Action::Noop));
        assert!(w.in_dialog());
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Enter)),
            Some(Action::SetProfileStyle(
                "gaming".to_string(),
                "gam".to_string(),
                "#888888".to_string()
            ))
        );

        // An invalid colour keeps the dialog open instead of submitting.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Down));
        w.dialog_key(dialog_key(KeyCode::Down));
        w.dialog_key(dialog_key(KeyCode::Char('s')));
        w.dialog_key(dialog_key(KeyCode::Tab));
        for _ in 0..7 {
            w.dialog_key(dialog_key(KeyCode::Backspace));
        }
        for c in "nope".chars() {
            w.dialog_key(dialog_key(KeyCode::Char(c)));
        }
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Enter)), Some(Action::Noop));
        assert!(w.in_dialog());
    }

    #[test]
    fn profile_membership_editor_toggles_and_saves() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        // Open the first (not_live) profile's membership: a is checked.
        w.dialog_key(dialog_key(KeyCode::Char('m')));
        // Toggle `a` off, move to `c` and toggle it on.
        w.dialog_key(dialog_key(KeyCode::Char(' ')));
        w.dialog_key(dialog_key(KeyCode::Down));
        w.dialog_key(dialog_key(KeyCode::Down));
        w.dialog_key(dialog_key(KeyCode::Char(' ')));
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Enter)),
            Some(Action::SetProfileModules(
                "not_live".to_string(),
                vec!["c".to_string()]
            ))
        );

        // Esc returns to the list instead of closing.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "not_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Char('m')));
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Esc)), Some(Action::Noop));
        assert!(w.in_dialog());
    }

    #[test]
    fn profiles_dialog_enter_activates_selected_profile_and_reserved_returns_auto() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();

        // Reserved profile selected on open: Enter returns to "auto".
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "currently_live".to_string(), modules);
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Enter)),
            Some(Action::SetProfileActive("auto".to_string()))
        );
        assert!(!w.in_dialog(), "activation closes the dialog");

        // Move down with j to the custom profile and activate with Enter.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "currently_live".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Char('j')));
        w.dialog_key(dialog_key(KeyCode::Char('j')));
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Enter)),
            Some(Action::SetProfileActive("gaming".to_string()))
        );
        assert!(!w.in_dialog(), "activation closes the dialog");

        // Up/k goes back; reserved still maps to auto.
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "gaming".to_string(), modules);
        w.dialog_key(dialog_key(KeyCode::Char('k')));
        assert_eq!(
            w.dialog_key(dialog_key(KeyCode::Enter)),
            Some(Action::SetProfileActive("auto".to_string()))
        );
    }

    #[test]
    fn profiles_dialog_renders_reserved_and_custom_labels() {
        let mut w = ModulesWindow::new();
        let (profiles, modules) = profile_actions();
        w.open_profiles_dialog(profiles, "currently_live".to_string(), modules);
        let stats = stats_with_modules(1);
        let screen = render(&mut w, &stats, 120, 30);
        assert!(screen.contains(" profiles "), "title missing:\n{screen}");
        assert!(screen.contains("[reserved]"), "reserved label missing:\n{screen}");
        assert!(screen.contains("[custom]"), "custom label missing:\n{screen}");
        assert!(screen.contains("gaming"));
        assert!(screen.contains("enter activate"), "activate hint missing:\n{screen}");
        assert!(screen.contains("m members"), "membership hint missing:\n{screen}");
    }

    #[test]
    fn autostart_dialog_confirms_with_set_autostart() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        assert!(!w.in_dialog());
        // Opening targets the OPPOSITE of the current state (false -> enable).
        w.open_autostart_dialog("m0".to_string(), false);
        assert!(w.in_dialog());
        let action = w.dialog_key(dialog_key(KeyCode::Enter));
        assert_eq!(action, Some(Action::SetAutostart("m0".to_string(), true)));
        assert!(!w.in_dialog(), "confirm closes the dialog");

        // `y` confirms too, and a module already on targets disable.
        w.open_autostart_dialog("m1".to_string(), true);
        let action = w.dialog_key(dialog_key(KeyCode::Char('y')));
        assert_eq!(action, Some(Action::SetAutostart("m1".to_string(), false)));
    }

    #[test]
    fn autostart_dialog_cancels_with_esc_or_n() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        w.open_autostart_dialog("m0".to_string(), true);
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Esc)), Some(Action::Noop));
        assert!(!w.in_dialog(), "esc closes the dialog");

        w.open_autostart_dialog("m0".to_string(), true);
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Char('n'))), Some(Action::Noop));
        assert!(!w.in_dialog(), "n closes the dialog");
    }

    #[test]
    fn autostart_dialog_renders_the_module_and_action() {
        let mut w = ModulesWindow::new();
        let stats = stats_with_modules(2);
        w.open_autostart_dialog("m0".to_string(), false);
        let screen = render(&mut w, &stats, 120, 30);
        assert!(screen.contains(" autostart "), "dialog title missing:\n{screen}");
        assert!(
            screen.contains("Enable autostart for m0?"),
            "dialog prompt missing:\n{screen}"
        );
        assert!(screen.contains("[y] yes"), "dialog hint missing:\n{screen}");
    }

    #[test]
    fn cost_dialog_edits_and_submits_a_price() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        // Prefilled with the current value ("10"); backspace twice, type 42.
        w.open_price_dialog("m0".to_string(), "10".to_string());
        assert!(w.in_dialog());
        w.dialog_key(dialog_key(KeyCode::Backspace));
        w.dialog_key(dialog_key(KeyCode::Backspace));
        w.dialog_key(dialog_key(KeyCode::Char('4')));
        w.dialog_key(dialog_key(KeyCode::Char('2')));
        let action = w.dialog_key(dialog_key(KeyCode::Enter));
        assert_eq!(
            action,
            Some(Action::SetModulePrice("m0".to_string(), "42".to_string()))
        );
        assert!(!w.in_dialog(), "submit closes the dialog");

        // Non-digit keys are ignored; empty input submits as-is (free).
        w.open_price_dialog("m0".to_string(), String::new());
        w.dialog_key(dialog_key(KeyCode::Char('x')));
        let action = w.dialog_key(dialog_key(KeyCode::Enter));
        assert_eq!(action, Some(Action::SetModulePrice("m0".to_string(), String::new())));
    }

    #[test]
    fn rank_dialog_accepts_a_decimal_and_cancels_with_esc() {
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        w.open_rank_dialog("m0".to_string(), String::new());
        for c in "0.5".chars() {
            w.dialog_key(dialog_key(KeyCode::Char(c)));
        }
        let action = w.dialog_key(dialog_key(KeyCode::Enter));
        assert_eq!(action, Some(Action::SetModuleRank("m0".to_string(), "0.5".to_string())));

        w.open_rank_dialog("m0".to_string(), "0.25".to_string());
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Esc)), Some(Action::Noop));
        assert!(!w.in_dialog(), "esc closes the dialog");
    }

    #[test]
    fn cost_and_rank_dialogs_render() {
        let mut w = ModulesWindow::new();
        let stats = stats_with_modules(1);
        w.open_price_dialog("m0".to_string(), "42".to_string());
        let screen = render(&mut w, &stats, 120, 30);
        assert!(screen.contains(" cost "), "cost title missing:\n{screen}");
        assert!(screen.contains("Cost (points) for m0:"), "cost prompt missing:\n{screen}");
        assert!(screen.contains("> 42"), "cost input missing:\n{screen}");

        w.open_rank_dialog("m0".to_string(), "0.50".to_string());
        let screen = render(&mut w, &stats, 120, 30);
        assert!(screen.contains(" rank "), "rank title missing:\n{screen}");
        assert!(
            screen.contains("Minimum rank (0-1) for m0:"),
            "rank prompt missing:\n{screen}"
        );
    }

    #[test]
    fn authority_dialog_opens_on_the_current_tier_and_lists_all_five() {
        use crate::db::default_authority_tiers;
        let mut w = ModulesWindow::new();
        let tiers = default_authority_tiers();
        assert_eq!(
            tiers.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["user", "sponsor", "mod", "admin", "owner"]
        );
        w.open_authority_dialog("m0".to_string(), 3, tiers.clone());
        match &w.dialog {
            Some(super::ModuleDialog::Authority {
                module,
                tiers: got,
                selected,
            }) => {
                assert_eq!(module, "m0");
                assert_eq!(got, &tiers);
                assert_eq!(*selected, 3, "admin (3) must be highlighted");
            }
            other => panic!("wrong dialog: {other:?}"),
        }
    }

    #[test]
    fn authority_dialog_navigates_and_submits_the_selected_value() {
        use crate::db::default_authority_tiers;
        use crate::hotkeys::Action;
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        w.open_authority_dialog("m0".to_string(), 2, default_authority_tiers());
        // Down with `s`, then up with `w`, then down again with `s`.
        w.dialog_key(dialog_key(KeyCode::Char('s')));
        w.dialog_key(dialog_key(KeyCode::Char('w')));
        w.dialog_key(dialog_key(KeyCode::Char('s')));
        let action = w.dialog_key(dialog_key(KeyCode::Enter));
        assert_eq!(
            action,
            Some(Action::SetModuleAuthority("m0".to_string(), 3)),
            "mod (2) + one down = admin (3)"
        );
        assert!(!w.in_dialog(), "submit closes the dialog");

        // Esc cancels.
        w.open_authority_dialog("m0".to_string(), 2, default_authority_tiers());
        assert_eq!(w.dialog_key(dialog_key(KeyCode::Esc)), Some(Action::Noop));
        assert!(!w.in_dialog());
    }

    #[test]
    fn authority_dialog_renders_the_tiers_and_hint() {
        use crate::db::default_authority_tiers;
        let mut w = ModulesWindow::new();
        let stats = stats_with_modules(1);
        w.open_authority_dialog("m0".to_string(), 2, default_authority_tiers());
        let screen = render(&mut w, &stats, 120, 30);
        assert!(screen.contains(" permissions "), "title missing:\n{screen}");
        assert!(screen.contains("Authority for m0:"), "module missing:\n{screen}");
        for tier in ["user", "sponsor", "mod", "admin", "owner"] {
            assert!(screen.contains(tier), "tier {tier} missing:\n{screen}");
        }
        assert!(screen.contains("> mod"), "current tier not highlighted:\n{screen}");
        assert!(screen.contains("Enter to save"), "hint missing:\n{screen}");
    }

    #[test]
    fn editor_esc_n_discards_changes() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-discard-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join(".env"), "SECRET=s3\n").unwrap();
        std::fs::write(tmp.join("config.json"), r#"{"model":"mms"}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());
        let hk = default_hotkeys();

        // Edit a value: Enter starts editing, Enter again finishes it.
        w.editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(w.editing.as_ref().unwrap().edit_mode, "Enter must start editing");
        for c in "MODIFIED".chars() {
            w.editor_key(key(c), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(!w.editing.as_ref().unwrap().edit_mode, "Enter must finish editing");
        // Esc → n discards: editor exits, file untouched.
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        assert!(w.in_editor(), "should await confirmation");
        w.editor_key(key('n'), &hk);
        assert!(!w.in_editor(), "discard should exit");

        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap()).unwrap();
        assert_eq!(cfg["model"], "mms", "discard should not save: {}", cfg);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn editor_paste_keeps_the_text_in_order_at_the_cursor() {
        // Regression: pasting inserted each char at the SAME cursor index, so
        // every char landed before the previous one and the paste came out
        // reversed -- "https://" became "//:sptth". A paste is ONE logical
        // edit at the cursor, in the order the text arrives.
        let tmp = std::env::temp_dir().join(format!("cockatiel-paste-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("config.json"), r#"{"model":"mms","model_source":""}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());

        // Select the `model_source` value row directly (its path is the key
        // "model_source"), so the test does not depend on the flatten order.
        {
            use super::Seg;
            let idx = w
                .editing
                .as_ref()
                .unwrap()
                .rows
                .iter()
                .position(|r| {
                    matches!(r.path.first(), Some(Seg::Key(k)) if k == "model_source")
                })
                .expect("model_source row must exist");
            let mut ed = w.editing.take().unwrap();
            ed.selected = idx;
            w.editing = Some(ed);
        }

        let url = "https://huggingface.co/facebook/mms-1b-all";
        assert!(w.editor_paste(url), "paste should be consumed by the editor");

        let row = w.editing.as_ref().unwrap().rows[w.editing.as_ref().unwrap().selected].clone();
        assert_eq!(row.value, url, "paste must arrive in order, not reversed");
        assert_eq!(
            row.cursor,
            row.value.chars().count(),
            "cursor must sit after the pasted text"
        );

        // Pasting in the middle (cursor moved back two chars) inserts there.
        let mut ed = w.editing.take().unwrap();
        ed.rows[ed.selected].cursor = ed.rows[ed.selected].value.chars().count() - 2;
        w.editing = Some(ed);
        assert!(w.editor_paste("XX"));
        let row = w.editing.as_ref().unwrap().rows[w.editing.as_ref().unwrap().selected].clone();
        assert_eq!(
            row.value,
            "https://huggingface.co/facebook/mms-1b-aXXll",
            "mid-string paste must splice at the cursor"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn editor_backspace_on_empty_removes_row() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-editor-rem-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("config.json"), r#"{"model":"mms","channels":["a","b"]}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());
        let hk = default_hotkeys();

        // Remove `model`: select it, clear its value, then backspace to trigger
        // removal of the empty row.
        let model_idx = w
            .editing
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|r| r.kind == super::RowKind::Scalar && r.path.last() == Some(&super::Seg::Key("model".into())))
            .unwrap();
        while w.editing.as_ref().unwrap().selected < model_idx {
            w.editor_key(key('s'), &hk);
        }
        // Enter starts editing; clear "mms" then backspace once more to remove
        // the now-empty row, then stop editing (Esc keeps the value).
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        for _ in 0.."mms".chars().count() {
            w.editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        assert!(
            !w.editing.as_ref().unwrap().rows.iter().any(|r| r.path.last() == Some(&super::Seg::Key("model".into()))),
            "model row should be removed"
        );

        // Remove channels[0]; channels[1] must re-index to [0].
        let c0 = w
            .editing
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|r| r.path.last() == Some(&super::Seg::Idx(0)))
            .unwrap();
        // Navigate to c0 in whichever direction it lies from the current row.
        loop {
            let sel = w.editing.as_ref().unwrap().selected;
            if sel < c0 {
                w.editor_key(key('s'), &hk);
            } else if sel > c0 {
                w.editor_key(key('w'), &hk);
            } else {
                break;
            }
        }
        // Enter to edit, clear "a" then backspace again to remove the empty
        // row, then stop editing.
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        let remaining: Vec<usize> = w
            .editing
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .filter_map(|r| match r.path.last() {
                Some(super::Seg::Idx(i)) => Some(*i),
                _ => None,
            })
            .collect();
        assert_eq!(remaining, vec![0], "channels[1] should re-index to [0]: {:?}", remaining);

        // Esc → y saves; model gone, channels = ["b"].
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        w.editor_key(key('y'), &hk);
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap()).unwrap();
        assert!(cfg.get("model").is_none(), "cfg: {}", cfg);
        assert_eq!(cfg["channels"], serde_json::json!(["b"]), "cfg: {}", cfg);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// In edit mode the letters `j`/`k` are text, not navigation; in nav mode
    /// they still move the selection. This is the whole point of the mode.
    #[test]
    fn edit_mode_types_j_and_k_while_nav_moves() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-jk-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("config.json"), r#"{"model":"mms"}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());
        let hk = default_hotkeys();

        // Nav mode: j/k move.
        let start = w.editing.as_ref().unwrap().selected;
        w.editor_key(key('s'), &hk);
        assert_eq!(
            w.editing.as_ref().unwrap().selected,
            start + 1,
            "j must move down in nav mode"
        );
        w.editor_key(key('w'), &hk);
        assert_eq!(
            w.editing.as_ref().unwrap().selected,
            start,
            "k must move up in nav mode"
        );

        // Select the `model` scalar and start editing.
        let model_idx = w
            .editing
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|r| r.kind == super::RowKind::Scalar
                && r.path.last() == Some(&super::Seg::Key("model".into())))
            .unwrap();
        while w.editing.as_ref().unwrap().selected < model_idx {
            w.editor_key(key('s'), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(w.editing.as_ref().unwrap().edit_mode);

        // Edit mode: j/k are inserted literally and do NOT move the selection.
        w.editor_key(key('j'), &hk);
        w.editor_key(key('k'), &hk);
        let sel = w.editing.as_ref().unwrap().selected;
        let row = &w.editing.as_ref().unwrap().rows[sel];
        assert_eq!(row.value, "mmsjk", "j/k must be typed literally in edit mode");
        assert_eq!(row.cursor, row.value.chars().count());
        assert_eq!(sel, model_idx, "typing must not move the selection");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Shift+Enter inserts a newline, and a committed multi-line value is what
    /// gets written on save.
    #[test]
    fn shift_enter_makes_a_multiline_value_that_round_trips() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-multiline-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("config.json"), r#"{"model":"mms"}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());
        let hk = default_hotkeys();

        let model_idx = w
            .editing
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|r| r.kind == super::RowKind::Scalar
                && r.path.last() == Some(&super::Seg::Key("model".into())))
            .unwrap();
        while w.editing.as_ref().unwrap().selected < model_idx {
            w.editor_key(key('s'), &hk);
        }
        // Enter, Shift+Enter, "next", Enter.
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT), &hk);
        for c in "next".chars() {
            w.editor_key(key(c), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert_eq!(
            w.editing.as_ref().unwrap().rows[model_idx].value,
            "mms\nnext",
            "Shift+Enter must insert a newline"
        );

        // Esc → confirm → y writes the multi-line value back.
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        w.editor_key(key('y'), &hk);
        assert!(!w.in_editor());

        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap()).unwrap();
        assert_eq!(cfg["model"], "mms\nnext", "cfg: {}", cfg);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Saving is still allowed with an invalid row: `y` writes whatever was
    /// typed. The banner names the offending row so the choice is informed.
    #[test]
    fn save_with_an_invalid_row_still_writes_on_y() {
        let tmp = std::env::temp_dir().join(format!("cockatiel-invalid-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("config.json"), r#"{"port":9734}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());
        let hk = default_hotkeys();

        let port_idx = w
            .editing
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|r| r.kind == super::RowKind::Scalar
                && r.path.last() == Some(&super::Seg::Key("port".into())))
            .unwrap();
        while w.editing.as_ref().unwrap().selected < port_idx {
            w.editor_key(key('s'), &hk);
        }
        // Enter, clear "9734", type "abc" (no longer a number), Enter.
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        for _ in 0..4 {
            w.editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        }
        for c in "abc".chars() {
            w.editor_key(key(c), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert_eq!(w.editing.as_ref().unwrap().rows[port_idx].value, "abc");

        // The row is invalid and the warning names it.
        let warning = super::invalid_summary(&w.editing.as_ref().unwrap().rows).expect("invalid");
        assert!(warning.contains("port"), "warning: {}", warning);
        assert!(warning.contains("not a valid number"), "warning: {}", warning);

        // Esc → confirm, then y saves anyway.
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        assert!(w.editing.as_ref().unwrap().confirm_save);
        w.editor_key(key('y'), &hk);
        assert!(!w.in_editor());

        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap()).unwrap();
        // `json_value` re-encodes "abc" as a string; the point is the typed
        // text was written, not rejected.
        assert_eq!(cfg["port"], "abc", "cfg: {}", cfg);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ── minimap ─────────────────────────────────────────────────────────

    #[test]
    fn semver_parts_use_pastel_colours_and_keep_padding() {
        let chart = crate::rank_chart::chart();
        let spans = super::semver_spans("1.2.3   ", ratatui::style::Style::default());
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "1.2.3   ");
        assert_eq!(
            spans[0].style.fg,
            Some(chart.semver_color(0).unwrap_or(Color::Rgb(255, 168, 168)))
        );
        assert_eq!(
            spans[2].style.fg,
            Some(chart.semver_color(1).unwrap_or(Color::Rgb(168, 230, 168)))
        );
        assert_eq!(
            spans[4].style.fg,
            Some(chart.semver_color(2).unwrap_or(Color::Rgb(168, 192, 255)))
        );
    }

    #[test]
    fn minimap_geometry_fills_short_lists_and_tracks_scroll() {
        // A list that fits the viewport gets a full-height thumb.
        assert_eq!(super::minimap_geometry(5, 10, 0), (5, 0, 5));
        // Top of a scrollable list.
        let (height, start, len) = super::minimap_geometry(100, 10, 0);
        assert_eq!(height, 10);
        assert_eq!(start, 0);
        assert!(len >= 1 && len <= height);
        // Bottom of the same list: the thumb ends exactly at the bottom.
        let (height, start, len) = super::minimap_geometry(100, 10, 90);
        assert_eq!(height, 10);
        assert_eq!(start + len, height);
        // Empty lists and zero-height viewports are safe.
        assert_eq!(super::minimap_geometry(0, 0, 0), (0, 0, 0));
        assert_eq!(super::minimap_geometry(0, 10, 0), (0, 0, 0));
        assert_eq!(super::minimap_geometry(10, 0, 0), (0, 0, 0));
        // A compressed list still has at least one thumb row.
        let (height, _, len) = super::minimap_geometry(1000, 3, 0);
        assert_eq!(height, 3);
        assert!(len >= 1 && len <= height);
    }

    #[test]
    fn only_fault_states_count_as_minimap_errors() {
        let mut m = module("m");
        for status in ["error", "crashed", "startup failed: boom"] {
            m.status = status.to_string();
            assert!(super::module_error(&m), "{status} must be an error");
        }
        m.status = "connected".to_string();
        m.alive = false;
        assert!(super::module_error(&m), "a dead module is an error");

        m.alive = true;
        for status in [
            "offline",
            "disconnected",
            "stopped",
            "starting",
            "building",
            "restarting",
        ] {
            m.status = status.to_string();
            assert!(!super::module_error(&m), "{status} is lifecycle, not an error");
        }
    }

    #[test]
    fn minimap_marks_errors_prompts_and_both_across_the_flash_phase() {
        let mut stats = stats_with(&[
            ("err", "preprocess"),
            ("wait", "preprocess"),
            ("both", "preprocess"),
        ]);
        stats.module_entries[0].status = "error".to_string();
        stats.module_entries[2].status = "crashed".to_string();
        let prompts = [prompt_from("wait"), prompt_from("both")];
        let (width, height) = (140u16, 40u16);
        let layout = layout_with_prompts(&stats, &prompts, width);
        let strip_x = width - 2;

        let lit = render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &stats,
            width,
            height,
            &prompts,
        );
        let err_y = module_row_y(&lit, &layout, "err");
        let wait_y = module_row_y(&lit, &layout, "wait");
        let both_y = module_row_y(&lit, &layout, "both");
        assert_eq!(lit[(strip_x, err_y)].fg, Color::Red);
        assert_eq!(lit[(strip_x, wait_y)].fg, Color::LightBlue);
        assert_eq!(lit[(strip_x, both_y)].fg, Color::Magenta);

        let mut dark_stats = stats.clone();
        dark_stats.pause_flash_tick = crate::app::AppState::PROMPT_FLASH_TICKS;
        let dark = render_buffer_with_prompts(
            &mut ModulesWindow::new(),
            &dark_stats,
            width,
            height,
            &prompts,
        );
        let dark_wait_y = module_row_y(&dark, &layout, "wait");
        let dark_both_y = module_row_y(&dark, &layout, "both");
        assert_ne!(
            dark[(strip_x, dark_wait_y)].fg,
            Color::LightBlue,
            "a prompt-only marker must blink off"
        );
        assert_ne!(dark[(strip_x, dark_wait_y)].symbol(), "█");
        assert_eq!(
            dark[(strip_x, dark_both_y)].fg,
            Color::Red,
            "the error half of a both-marker survives the dark phase"
        );
        assert_eq!(dark[(strip_x, err_y)].fg, Color::Red);
    }

    #[test]
    fn minimap_thumb_is_contiguous_and_reaches_the_bottom_at_max_scroll() {
        let stats = stats_with_modules(40);
        let (width, height) = (140u16, 20u16);
        let rows = super::grouped_rows(&stats);
        let lines = super::grouped_lines(&rows);
        let mut win = ModulesWindow::new();
        win.selected = rows.len() - 1;
        let buf = render_buffer_with_prompts(&mut win, &stats, width, height, &[]);
        let strip_x = width - 2;
        let list_top = 2u16;
        let visible = height - 3;
        let (strip_h, start, len) =
            super::minimap_geometry(lines.len(), visible as usize, win.scroll);
        assert!(strip_h > 0);
        assert_eq!(start + len, strip_h, "the thumb must reach the bottom");

        let thumb_rows: Vec<usize> = (0..strip_h)
            .filter(|row| bg_at(&buf, strip_x as usize, list_top + *row as u16) == Color::DarkGray)
            .collect();
        assert!(!thumb_rows.is_empty(), "no thumb was drawn");
        for pair in thumb_rows.windows(2) {
            assert_eq!(pair[0] + 1, pair[1], "thumb rows must be contiguous");
        }
        assert_eq!(*thumb_rows.last().unwrap(), strip_h - 1);
        assert!(
            list_top + strip_h as u16 <= 1 + (height - 2),
            "the strip must never draw past the list viewport"
        );
    }

    #[test]
    fn minimap_stops_before_the_database_section() {
        let stats = stats_with_modules(2);
        let (width, height) = (140u16, 40u16);
        let buf = render_buffer_with_prompts(&mut ModulesWindow::new(), &stats, width, height, &[]);
        let rows = super::grouped_rows(&stats);
        let lines = super::grouped_lines(&rows);
        let (strip_h, _, _) = super::minimap_geometry(lines.len(), (height - 3) as usize, 0);
        let strip_x = width - 2;
        let strip_bottom = 2 + strip_h as u16 - 1;
        let db_y = row_y(&buf, "[DATABASES]");
        assert!(strip_bottom < db_y, "the strip ran into [DATABASES]");
        for y in db_y..height {
            assert_ne!(buf[(strip_x, y)].symbol(), "│");
            assert_ne!(buf[(strip_x, y)].symbol(), "█");
            assert_ne!(buf[(strip_x, y)].bg, Color::DarkGray);
        }
    }

    #[test]
    fn the_table_stops_before_the_minimap_strip() {
        let stats = stats_with(&[("m", "preprocess")]);
        let width = 84u16;
        let layout = layout_with_prompts(&stats, &[], width);
        assert!(
            layout.used() <= (width - 3) as usize,
            "the table allocated {} cells past the strip",
            layout.used()
        );
        assert!(
            super::module_columns::display_width(&layout.header_line()) <= (width - 3) as usize,
            "the header must not paint over the strip"
        );
    }
}

#[cfg(test)]
mod editor_scroll_tests {
    use super::{
        editor_lines, editor_scroll_for, editor_selected_line, EditorLine, EditorRow, ModulesWindow,
        RowKind, Seg, ValueKind, SCROLL_MARGIN,
    };
    use crate::app::ConfigTarget;

    fn row(source: &str, depth: usize) -> EditorRow {
        EditorRow {
            source: source.to_string(),
            path: vec![Seg::Key(format!("k{}", depth))],
            value: "v".to_string(),
            cursor: 0,
            is_secret: source == "env",
            kind: RowKind::Scalar,
            orig_kind: ValueKind::Str,
            add_base: String::new(),
            original: "v".to_string(),
        }
    }

    /// `n` rows in one section.
    fn rows_in_one_section(n: usize) -> Vec<EditorRow> {
        (0..n).map(|i| row("json", i)).collect()
    }

    // ── the display-line model ──────────────────────────────────────────

    #[test]
    fn a_row_costs_two_display_lines_and_a_section_costs_one_header() {
        let lines = editor_lines(&rows_in_one_section(3));
        // 1 header + (3 rows x 2 lines) - 1 (no trailing blank)
        assert_eq!(lines.len(), 1 + 3 * 2 - 1);
        assert!(matches!(lines[0], EditorLine::Header { .. }));
        assert_eq!(
            lines.iter().filter(|l| matches!(l, EditorLine::Header { .. })).count(),
            1
        );
    }

    #[test]
    fn a_header_appears_once_per_section_not_once_per_scrolled_row() {
        // The old renderer compared against an empty previous source, so it drew
        // a header for the first visible row no matter which section it was in.
        let mut rows = rows_in_one_section(3);
        rows.extend((0..3).map(|i| row("env", i)));
        let lines = editor_lines(&rows);
        assert_eq!(
            lines.iter().filter(|l| matches!(l, EditorLine::Header { .. })).count(),
            2,
            "exactly two headers: one per source"
        );
    }

    #[test]
    fn display_lines_are_not_one_to_one_with_rows() {
        // This mismatch is the bug: scroll maths that assumed 1 line per row
        // under-counted the viewport and let the cursor row fall off the bottom.
        let rows = rows_in_one_section(10);
        assert!(
            editor_lines(&rows).len() > rows.len(),
            "display lines must exceed row count, or the old maths was fine"
        );
    }

    #[test]
    fn the_selected_row_maps_to_its_own_display_line() {
        let lines = editor_lines(&rows_in_one_section(8));
        for (row_idx, _) in rows_in_one_section(8).iter().enumerate() {
            let at = editor_selected_line(&lines, row_idx);
            assert!(
                matches!(lines[at], EditorLine::Row { index, .. } if index == row_idx),
                "row {} resolved to the wrong display line {}",
                row_idx,
                at
            );
        }
    }

    // ── the 3-line scroll margin ────────────────────────────────────────

    #[test]
    fn the_view_does_not_scroll_until_the_cursor_is_within_the_margin() {
        // 20 visible lines, cursor at visual line 5 (0-indexed): 5 lines of
        // context above, so scroll must stay put.
        let s = editor_scroll_for(5, 0, 20, SCROLL_MARGIN, 200);
        assert_eq!(s, 0, "scrolled too eagerly at line 5");
    }

    #[test]
    fn the_cursor_is_pushed_to_the_third_line_from_the_top() {
        // Cursor at line 2 with scroll 0: too close to the top, so scroll back
        // until the cursor sits `margin` lines down.
        let s = editor_scroll_for(2, 0, 20, SCROLL_MARGIN, 200);
        assert_eq!(s, 0, "cannot scroll above the start of the content");
        // Now from a scrolled position: line 3 with scroll 0 -> stay.
        assert_eq!(editor_scroll_for(3, 0, 20, SCROLL_MARGIN, 200), 0);
        // Line 4 is one past the margin; still no scroll needed.
        assert_eq!(editor_scroll_for(4, 0, 20, SCROLL_MARGIN, 200), 0);
    }

    #[test]
    fn the_cursor_is_pushed_to_the_third_line_from_the_bottom() {
        // Cursor at line 25, viewport 20, scroll 0: needs scroll = 25+3+1-20 = 9,
        // leaving the cursor at index 16, which is 3 lines up from the bottom.
        let s = editor_scroll_for(25, 0, 20, SCROLL_MARGIN, 200);
        assert_eq!(s, 9);
        let cursor_at = 25 - s;
        assert_eq!(cursor_at, 16);
        assert_eq!(
            (20 - 1) - cursor_at,
            SCROLL_MARGIN,
            "cursor should sit 3 lines up from the bottom edge"
        );
    }

    #[test]
    fn the_view_only_scrolls_once_the_cursor_enters_the_margin_band() {
        // Stepping down one line at a time, the view must hold still until the
        // cursor is within the margin, then track it so the cursor stays exactly
        // 3 lines up from the bottom edge.
        let visible = 20usize;
        let mut scroll = 0usize;
        let mut first_scroll_at = None;
        for line in 0..40 {
            let next = editor_scroll_for(line, scroll, visible, SCROLL_MARGIN, 200);
            if next != scroll {
                if first_scroll_at.is_none() {
                    first_scroll_at = Some(line);
                }
                // Once scrolling has begun, the cursor is pinned 3 from the
                // bottom on every subsequent step.
                assert_eq!(
                    line - next,
                    visible - 1 - SCROLL_MARGIN,
                    "cursor drifted from the margin at line {}",
                    line
                );
            }
            scroll = next;
        }
        // Scrolling starts when the cursor first has fewer than `margin` lines
        // below it: line 16 still has 3, line 17 has only 2.
        assert_eq!(first_scroll_at, Some(visible - SCROLL_MARGIN));
    }

    #[test]
    fn the_view_is_still_while_the_cursor_has_room_to_move() {
        // No scrolling at all while the cursor travels through the middle band.
        let visible = 20usize;
        let scroll = 0usize;
        for line in SCROLL_MARGIN..=(visible - 1 - SCROLL_MARGIN) {
            assert_eq!(
                editor_scroll_for(line, scroll, visible, SCROLL_MARGIN, 200),
                scroll,
                "scrolled at line {} but the cursor had room on both sides",
                line
            );
        }
    }

    #[test]
    fn the_cursor_is_always_visible_no_matter_where_it_goes() {
        // Walk the cursor across a long list, keeping the real scroll, and assert
        // it never lands outside the viewport.
        let total = 500usize;
        let visible = 20usize;
        let mut scroll = 0usize;
        for line in 0..total {
            scroll = editor_scroll_for(line, scroll, visible, SCROLL_MARGIN, total);
            assert!(
                line >= scroll && line < scroll + visible,
                "cursor at display line {} is outside the viewport {}..{} (scroll {})",
                line,
                scroll,
                scroll + visible,
                scroll
            );
        }
    }

    #[test]
    fn a_short_viewport_degrades_to_keeping_the_cursor_visible() {
        // With fewer than 2*margin+1 lines there is no way to honour both
        // margins; the cursor must still never be pushed off screen.
        for visible in 1..=(SCROLL_MARGIN * 2) {
            let total = 40usize;
            for line in 0..total {
                let s = editor_scroll_for(line, 0, visible, SCROLL_MARGIN, total);
                assert!(
                    line >= s && line < s + visible,
                    "visible={} line={} scroll={} -> cursor off screen",
                    visible,
                    line,
                    s
                );
            }
        }
    }

    #[test]
    fn the_view_never_scrolls_past_the_end_of_the_content() {
        // Cursor on the very last line: the view should sit flush with the end,
        // not overshoot into blank space.
        let total = 25usize;
        let visible = 10usize;
        let s = editor_scroll_for(total - 1, 0, visible, SCROLL_MARGIN, total);
        assert_eq!(s, total - visible, "should sit flush with the end");
    }

    #[test]
    fn a_zero_height_viewport_is_safe() {
        assert_eq!(editor_scroll_for(5, 3, 0, SCROLL_MARGIN, 10), 0);
    }

    /// The end-to-end version of the reported bug: drive the REAL editor through
    /// real keypresses in a short window and assert the selected row's text is
    /// always on screen.
    #[test]
    fn the_selected_row_stays_on_screen_in_a_short_window() {
        use crate::app::Window;
        use crate::hotkeys::default_hotkeys;
        use crossterm::event::{KeyCode, KeyEvent};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use std::path::PathBuf;

        let tmp = std::env::temp_dir().join(format!("cockatiel-editor-scroll-{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()));
        std::fs::create_dir_all(&tmp).unwrap();
        // 12 settings -> plenty of rows for a 10-row window.
        let mut cfg = serde_json::Map::new();
        let mut ms = serde_json::Map::new();
        for i in 0..12 {
            ms.insert(format!("setting_number_{:02}", i), serde_json::json!(i));
        }
        cfg.insert("module_specific".to_string(), serde_json::Value::Object(ms));
        std::fs::write(
            tmp.join("config.json"),
            serde_json::to_string_pretty(&serde_json::Value::Object(cfg)).unwrap(),
        )
        .unwrap();

        // Short window: 10 rows tall, so the content overflows.
        let (w, h) = (60u16, 10u16);
        let mut win = ModulesWindow::new();
        win.start_config_editor(ConfigTarget::Module, "test-mod", tmp.clone());

        let colors = crate::colors::load_colors(&PathBuf::from(""));
        let stats = crate::db::GlobalStats::default();
        let hk = default_hotkeys();
        let area = Rect::new(0, 0, w, h);

        for step in 0..14 {
            let mut buf = Buffer::empty(area);
            win.render(area, &mut buf, true, &stats, &colors, &hk, &[]);
            let mut screen = String::new();
            for y in 0..h {
                for x in 0..w {
                    screen.push_str(buf[(x, y)].symbol());
                }
                screen.push('\n');
            }
            let ed = win.editing.as_ref().expect("still editing");
            // The selected row is drawn with a cyan highlight, so the presence
            // of cyan cells proves the selected row is actually on screen --
            // independent of what the row is called.
            let highlighted = (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .filter(|(x, y)| buf[(*x, *y)].bg == ratatui::style::Color::Cyan)
                .count();
            assert!(
                highlighted > 0,
                "step {}: the selected row (row {} of {}) is scrolled off screen -- \
                 nothing is highlighted:\n{}",
                step,
                ed.selected,
                ed.rows.len(),
                screen
            );
            if step < 13 {
                win.editor_key(
                    KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::NONE),
                    &hk,
                );
            }
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A multi-line scalar costs one `Row` line plus a `RowCont` per extra
    /// value line; a single-line or masked value never expands.
    #[test]
    fn a_multiline_value_expands_into_continuation_lines() {
        let mut multi = row("json", 0);
        multi.value = "a\nb\nc".to_string();
        let lines = editor_lines(&[multi]);
        assert_eq!(
            lines.iter().filter(|l| matches!(l, EditorLine::Row { .. })).count(),
            1,
            "one row line"
        );
        assert_eq!(
            lines.iter().filter(|l| matches!(l, EditorLine::RowCont { .. })).count(),
            2,
            "two continuation lines for a three-line value"
        );
        // The selected row still resolves to its first (`Row`) line.
        assert!(matches!(
            lines[editor_selected_line(&lines, 0)],
            EditorLine::Row { index: 0, .. }
        ));

        // A single-line value has no continuation lines.
        let one = editor_lines(&[row("json", 0)]);
        assert_eq!(
            one.iter().filter(|l| matches!(l, EditorLine::RowCont { .. })).count(),
            0
        );

        // A masked `.env` scalar never expands, even with a newline in it.
        let mut secret = row("env", 0);
        secret.value = "a\nb".to_string();
        let masked = editor_lines(&[secret]);
        assert_eq!(
            masked.iter().filter(|l| matches!(l, EditorLine::RowCont { .. })).count(),
            0,
            "secrets stay one line"
        );
    }

    #[test]
    fn selected_secret_row_reveals_only_the_tail_and_unselected_stays_masked() {
        assert_eq!(ModulesWindow::secret_row_display("sekret123", false), "*****");
        assert_eq!(ModulesWindow::secret_row_display("sekret123", true), "*****t123");
        assert_eq!(ModulesWindow::secret_row_display("1234", true), "*****1234");
        assert_eq!(ModulesWindow::secret_row_display("", true), "*****");
        assert_eq!(ModulesWindow::secret_row_display("ééééé", true), "*****éééé");
    }

    #[test]
    fn render_reveals_selected_env_tail_but_not_unselected_secrets() {
        use crate::app::Window;
        use crate::db::GlobalStats;
        let tmp = std::env::temp_dir().join(format!("cockatiel-secret-render-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join(".env"), "FIRST=alpha111\nSECOND=bravo222\n").unwrap();
        let mut w = ModulesWindow::new();
        w.start_config_editor(crate::app::ConfigTarget::Module, "test-mod", tmp.clone());
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 40);
        assert!(screen.contains("*****a111"), "selected first row should show its tail:\n{}", screen);
        assert!(!screen.contains("alpha111"), "selected row must not leak the whole secret:\n{}", screen);
        assert!(!screen.contains("bravo222"), "unselected secret must stay hidden:\n{}", screen);
        assert!(!screen.contains("o222"), "unselected secret tail must stay hidden:\n{}", screen);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The validation rule per [`ValueKind`], plus that non-scalars are exempt.
    #[test]
    fn row_validation_error_accepts_valid_and_rejects_invalid() {
        use super::row_validation_error;
        fn scalar(source: &str, seg: Seg, value: &str, kind: ValueKind) -> EditorRow {
            EditorRow {
                source: source.to_string(),
                path: vec![seg],
                value: value.to_string(),
                cursor: 0,
                is_secret: source == "env",
                kind: RowKind::Scalar,
                orig_kind: kind,
                add_base: String::new(),
                original: String::new(),
            }
        }
        let key = |k: &str| Seg::Key(k.to_string());

        // `.env` cannot hold a newline.
        assert!(
            row_validation_error(&scalar("env", key("K"), "a\nb", ValueKind::Str)).is_some(),
            "an env newline must be invalid"
        );
        // A JSON number must stay numeric.
        assert_eq!(
            row_validation_error(&scalar("json", key("port"), "abc", ValueKind::Number)).as_deref(),
            Some("not a valid number")
        );
        assert_eq!(
            row_validation_error(&scalar("json", key("port"), "1\n2", ValueKind::Number)).as_deref(),
            Some("a newline isn't valid in a number")
        );
        // A JSON bool must be true/false.
        assert_eq!(
            row_validation_error(&scalar("json", key("b"), "yes", ValueKind::Bool)).as_deref(),
            Some("not a valid boolean (true/false)")
        );
        assert_eq!(
            row_validation_error(&scalar("json", key("b"), "true\n", ValueKind::Bool)).as_deref(),
            Some("a newline isn't valid in a boolean")
        );
        // An empty map key has nowhere to go.
        assert_eq!(
            row_validation_error(&scalar("json", key("   "), "x", ValueKind::Str)).as_deref(),
            Some("empty key")
        );

        // Valid cases.
        assert!(row_validation_error(&scalar("json", key("port"), "9734", ValueKind::Number)).is_none());
        assert!(row_validation_error(&scalar("json", key("b"), "true", ValueKind::Bool)).is_none());
        assert!(row_validation_error(&scalar("json", key("b"), "false", ValueKind::Bool)).is_none());
        assert!(row_validation_error(&scalar("json", key("s"), "a\nb", ValueKind::Str)).is_none());
        assert!(row_validation_error(&scalar("env", key("K"), "v", ValueKind::Str)).is_none());

        // Groups and "+" rows are not validated.
        let mut group = scalar("json", key(""), "", ValueKind::Str);
        group.kind = RowKind::Group;
        assert!(row_validation_error(&group).is_none());
        let mut add = scalar("json", key(""), "", ValueKind::Number);
        add.kind = RowKind::AddMap;
        assert!(row_validation_error(&add).is_none());
    }
}

#[cfg(test)]
mod editor_shape_tests {
    use super::ModulesWindow;
    use crate::app::{AppState, ConfigTarget, Window};

    fn app_with(win: ModulesWindow) -> AppState {
        let mut s = AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            crate::hotkeys::default_hotkeys(),
        );
        s.tree = crate::bsp::tree_with_window(crate::bsp::ViewType::ModuleManager, Box::new(win));
        s
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cockatiel-shape-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"module_specific":{"a":1,"b":2,"c":3}}"#).unwrap();
        dir
    }

    /// Entering the config editor takes over the whole modules pane with a
    /// completely different layout, so the draw loop must treat it as a screen
    /// shape change and repaint in full rather than diff a stale frame.
    #[test]
    fn entering_the_editor_changes_the_screen_shape() {
        let idle = app_with(ModulesWindow::new()).screen_shape(80, 24);

        let dir = scratch("edit");
        let mut w = ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Module, "test-mod", dir.clone());
        assert!(w.in_editor(), "the editor should be open");
        let editing = app_with(w).screen_shape(80, 24);
        assert_ne!(
            editing, idle,
            "entering the config editor must register as a shape change"
        );

        // A window that never opened the editor is back to the idle shape, so
        // leaving the editor drops back to the same fingerprint.
        assert_eq!(app_with(ModulesWindow::new()).screen_shape(80, 24), idle);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod derived_module_tests {
    use super::tests::{module, render};
    use super::{
        clamp_selected, grouped_rows, module_display_name, next_selectable, EntryKind, Group,
        ModulesWindow,
    };
    use crate::db::GlobalStats;

    fn stats(entries: &[(&str, &str, Option<&str>)]) -> GlobalStats {
        GlobalStats {
            module_entries: entries
                .iter()
                .map(|(name, position, derived_from)| {
                    let mut m = module(name);
                    m.position = position.to_string();
                    m.derived_from = derived_from.map(str::to_string);
                    m
                })
                .collect(),
            ..Default::default()
        }
    }

    fn module_names_in_group(stats: &GlobalStats, group: Group) -> Vec<String> {
        grouped_rows(stats)
            .iter()
            .filter(|r| r.group == group)
            .filter_map(|r| r.module_index())
            .map(|i| stats.module_entries[i].name.clone())
            .collect()
    }

    #[test]
    fn derivative_follows_its_base_even_when_engine_returns_it_first() {
        // Engine order has the derivative before its base; grouped_rows puts
        // the derivative directly under the base, and fixed stages order the
        // root blocks alphabetically by base name.
        let stats = stats(&[
            ("sr4-fish", "preprocess", Some("fish")),
            ("other", "preprocess", None),
            ("fish", "preprocess", None),
        ]);
        assert_eq!(
            module_names_in_group(&stats, Group::PreProcess),
            vec!["fish", "sr4-fish", "other"],
            "the derivative must sit directly beneath its base"
        );
    }

    #[test]
    fn inprocess_groups_linked_modules_into_one_contiguous_block() {
        let stats = stats(&[
            ("alpha", "inprocess", None),
            ("sr4-fish", "inprocess", Some("fish")),
            ("middle", "inprocess", None),
            ("fish", "inprocess", None),
            ("beta-fish", "inprocess", Some("fish")),
        ]);
        assert_eq!(
            module_names_in_group(&stats, Group::InProcess),
            vec!["alpha", "fish", "beta-fish", "sr4-fish", "middle"],
            "a linked base + descendants move to the base/first-occurrence block position as one contiguous unit"
        );
    }

    #[test]
    fn fixed_stages_sort_control_adapters_pre_and_post_alphabetically_by_root() {
        let mut stats = stats(&[
            ("zebra", "preprocess", None),
            ("alpha", "preprocess", None),
            ("zeta-adapter", "input", None),
            ("alpha-adapter", "input", None),
            ("post-z", "postprocess", None),
            ("post-a", "postprocess", None),
        ]);
        stats.module_entries[2].is_adapter = true;
        stats.module_entries[3].is_adapter = true;
        stats.module_entries.push({
            let mut m = module("z-control");
            m.position = "control".to_string();
            m.is_control = true;
            m
        });
        stats.module_entries.push({
            let mut m = module("a-control");
            m.position = "control".to_string();
            m.is_control = true;
            m
        });
        assert_eq!(
            module_names_in_group(&stats, Group::Control),
            vec!["a-control", "z-control"]
        );
        assert_eq!(
            module_names_in_group(&stats, Group::Adapters),
            vec!["alpha-adapter", "zeta-adapter"]
        );
        assert_eq!(
            module_names_in_group(&stats, Group::PreProcess),
            vec!["alpha", "zebra"]
        );
        assert_eq!(
            module_names_in_group(&stats, Group::PostProcess),
            vec!["post-a", "post-z"]
        );
    }

    #[test]
    fn linked_group_members_walks_to_the_root_and_collects_descendants() {
        let stats = stats(&[
            ("base", "inprocess", None),
            ("zeta", "inprocess", Some("base")),
            ("alpha", "inprocess", Some("base")),
            ("deep", "inprocess", Some("alpha")),
            ("other", "inprocess", None),
        ]);
        assert_eq!(
            super::linked_group_members(&stats, "deep"),
            vec!["base", "alpha", "deep", "zeta"]
        );
        assert_eq!(super::linked_group_members(&stats, "base"), vec!["base", "alpha", "deep", "zeta"]);
        assert_eq!(super::linked_group_members(&stats, "other"), vec!["other"]);
        assert_eq!(super::linked_group_members(&stats, "missing"), vec!["missing"]);
    }

    #[test]
    fn siblings_sort_by_name_after_the_base_and_chains_stay_together() {
        let stats = stats(&[
            ("fish", "preprocess", None),
            ("zeta-fish", "preprocess", Some("fish")),
            ("alpha-fish", "preprocess", Some("fish")),
            ("alpha-fish-deep", "preprocess", Some("alpha-fish")),
        ]);
        assert_eq!(
            module_names_in_group(&stats, Group::PreProcess),
            vec!["fish", "alpha-fish", "alpha-fish-deep", "zeta-fish"],
            "base first, then derivative subtrees by name"
        );
        assert_eq!(module_display_name(&stats, 1), "  zeta-fish");
        assert_eq!(module_display_name(&stats, 2), "  alpha-fish");
        assert_eq!(module_display_name(&stats, 3), "    alpha-fish-deep");
    }

    #[test]
    fn missing_base_leaves_the_derivative_at_normal_indent_in_its_own_group() {
        let stats = stats(&[
            ("sr4-fish", "inprocess", Some("fish")),
            ("clip", "preprocess", None),
        ]);
        assert_eq!(
            module_names_in_group(&stats, Group::InProcess),
            vec!["sr4-fish"]
        );
        assert_eq!(module_display_name(&stats, 0), "sr4-fish");
        let rows = grouped_rows(&stats);
        let row = rows
            .iter()
            .position(|r| r.kind == EntryKind::Module(0))
            .expect("derivative row");
        assert_eq!(rows[row].group, Group::InProcess);
    }

    #[test]
    fn derivative_is_grouped_with_its_base_stage_even_if_its_position_differs() {
        let stats = stats(&[
            ("fish", "preprocess", None),
            ("sr4-fish", "inprocess", Some("fish")),
        ]);
        assert_eq!(
            module_names_in_group(&stats, Group::PreProcess),
            vec!["fish", "sr4-fish"]
        );
        assert!(module_names_in_group(&stats, Group::InProcess).is_empty());
    }

    #[test]
    fn render_indents_derived_module_in_the_module_column_and_last_seen_selection_matches() {
        let stats = stats(&[
            ("sr4-fish", "preprocess", Some("fish")),
            ("fish", "preprocess", None),
        ]);
        let mut win = ModulesWindow::new();
        let screen = render(&mut win, &stats, 120, 24);
        let base_line = screen
            .lines()
            .find(|line| {
                line.contains("fish")
                    && !line.contains("sr4-fish")
                    && line.contains("connected")
            })
            .unwrap_or_else(|| panic!("base fish row not found in:\n{screen}"));
        let derived_line = screen
            .lines()
            .find(|line| line.contains("sr4-fish") && line.contains("connected"))
            .expect("derived row rendered");
        assert_eq!(
            derived_line.find("sr4-fish").unwrap(),
            base_line.find("fish").unwrap() + 2,
            "derived row must be indented two extra cells in the module column:\n{derived_line}"
        );
        assert!(
            derived_line.find("sr4-fish").unwrap() < derived_line.find("connected").unwrap()
        );

        // Selection/navigation indexes the reordered rows: the module row
        // directly after the base is the derivative.
        let rows = grouped_rows(&stats);
        let base_row = rows
            .iter()
            .position(|r| r.kind == EntryKind::Module(1))
            .unwrap();
        let next = next_selectable(base_row, rows.len(), &rows, 1);
        assert_eq!(next, base_row + 1);
        assert_eq!(
            rows[next].module_name(&stats).as_deref(),
            Some("sr4-fish")
        );
        assert_eq!(clamp_selected(next, rows.len()), next);
    }
}

#[cfg(test)]
mod engine_row_tests {
    //! The engine is a selectable row under a `[ENGINE]` header, ahead of the
    //! grouped module sections. `self.selected` therefore indexes a VIEW
    //! (`grouped_rows`) rather than `stats.module_entries`, and every site that
    //! used to index `module_entries` directly had to be re-derived. These
    //! tests pin the grouped index space, the display-line scroll, and the
    //! Shift+arrow stage moves, because the failure mode of getting any of them
    //! wrong is silent: the wrong row highlights, the wrong module gets
    //! stopped, or the list scrolls wrong.
    use super::{
        clamp_selected, scroll_for, next_selectable, grouped_rows, grouped_lines,
        grouped_selected_line, GroupedLine, GroupedRow, Group, EntryKind, header_label,
        StageDirection, ENGINE_REMOVED_STATUS, ENGINE_ROW, ENGINE_ROW_LABEL, Reload,
        ENGINE_CONFIG_KEYS, ms_color,
    };
    use crate::windows::module_columns::{self, Column, ColumnLayout};

    /// The column layout the window uses at this render width. The tests derive
    /// column positions from it instead of hard-coding the old fixed widths.
    fn layout_for(stats: &GlobalStats, width: u16) -> ColumnLayout {
        let prompts = std::collections::HashSet::new();
        let natural = super::natural_column_widths(stats, &prompts);
        ColumnLayout::new(
            width.saturating_sub(3) as usize,
            super::ordered_columns(&Column::fixed_all(), stats),
            &natural,
            &super::ColumnOverrides::default(),
        )
    }

    /// The byte index just past the TIME cell in a rendered line, accounting
    /// for the left border glyph's three UTF-8 bytes.
    fn ms_column_end(stats: &GlobalStats, width: u16) -> usize {
        let layout = layout_for(stats, width);
        3 + layout.x(&Column::Time) + layout.width(&Column::Time)
    }
    use crate::app::{ConfigTarget, Window};
    use crate::db::GlobalStats;
    use crate::hotkeys::{default_hotkeys, Action};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::tests::stats_with_modules;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())
    }

    fn down() -> KeyEvent {
        KeyEvent::new(KeyCode::Down, KeyModifiers::empty())
    }

    fn up() -> KeyEvent {
        KeyEvent::new(KeyCode::Up, KeyModifiers::empty())
    }

    fn shift_down() -> KeyEvent {
        KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)
    }

    fn shift_up() -> KeyEvent {
        KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)
    }

    /// The row index of the first row matching `group` + `kind`, so a test
    /// can name the row it means instead of hardcoding where a header sits.
    /// `kind` matches exactly, so a module row is located by its
    /// `module_entries` index (`EntryKind::Module(0)` for `m0`).
    fn row_index(rows: &[GroupedRow], group: Group, kind: EntryKind) -> Option<usize> {
        rows.iter().position(|r| r.group == group && r.kind == kind)
    }

    /// Stats whose modules carry explicit positions, so a test can build a
    /// group layout other than the all-pre-process one `stats_with_modules`
    /// makes.
    fn stats_with(pos: &[(&str, &str)]) -> GlobalStats {
        crate::db::GlobalStats {
            module_entries: pos
                .iter()
                .map(|(name, position)| {
                    let mut m = super::tests::module(name);
                    m.position = position.to_string();
                    m
                })
                .collect(),
            ..Default::default()
        }
    }

    // ── the row model ────────────────────────────────────────────────────

    #[test]
    fn grouped_rows_orders_engine_then_stage_groups() {
        let stats = stats_with(&[
            ("adapter", "input"),
            ("clip", "preprocess"),
            ("score", "inprocess"),
            ("term", "postprocess"),
        ]);
        let describe = |r: GroupedRow| format!("{:?}:{:?}", r.group, r.kind);
        let kinds: Vec<String> = grouped_rows(&stats).iter().map(|r| describe(*r)).collect();
        assert_eq!(
            kinds,
            vec![
                "Engine:Header",
                "Engine:Engine",
                "Adapters:Header",
                "Adapters:Module(0)",
                "PreProcess:Header",
                "PreProcess:Module(1)",
                "InProcess:Header",
                "InProcess:Module(2)",
                "PostProcess:Header",
                "PostProcess:Module(3)",
            ],
            "the groups must appear in pipeline order, each headed by its own \
             header and holding its own modules"
        );
    }

    /// Fixed stages sort alphabetically; in-process preserves the engine's
    /// chain order. Selection indexes that same order — so the highlighted row
    /// always names the module the action fires on.
    #[test]
    fn grouped_rows_sorts_fixed_groups_alphabetically_and_preserves_inprocess_order() {
        let stats = stats_with(&[
            ("Zebra", "preprocess"),
            ("alpha", "preprocess"),
            ("Mike", "preprocess"),
            ("bravo", "preprocess"),
            ("delta", "inprocess"),
            ("charlie", "inprocess"),
        ]);
        let rows = grouped_rows(&stats);

        // Headers still come first, and names are sorted within fixed groups.
        let names_in = |group: Group| -> Vec<String> {
            let mut out = Vec::new();
            let mut seen_header = false;
            for r in &rows {
                if r.group != group {
                    continue;
                }
                match r.kind {
                    EntryKind::Header => {
                        seen_header = true;
                        out.clear();
                    }
                    EntryKind::Module(i) => {
                        assert!(seen_header, "a module must follow its group header");
                        out.push(stats.module_entries[i].name.clone());
                    }
                    EntryKind::Engine => {}
                }
            }
            out
        };

        assert_eq!(
            names_in(Group::PreProcess),
            vec!["Mike", "Zebra", "alpha", "bravo"],
            "pre-process modules must sort alphabetically"
        );
        assert_eq!(
            names_in(Group::InProcess),
            vec!["delta", "charlie"],
            "in-process preserves the engine's chain order"
        );

        // The selection indexes the same order: the first module row in a group
        // resolves to the first rendered module.
        let first_pre = rows
            .iter()
            .find(|r| r.group == Group::PreProcess && matches!(r.kind, EntryKind::Module(_)))
            .and_then(|r| r.module_name(&stats));
        assert_eq!(first_pre.as_deref(), Some("Mike"));
    }

    #[test]
    fn a_module_without_a_known_position_falls_into_preprocess() {
        // `output` is the engine's alias for the post-process stage; anything
        // unrecognised falls into pre-process, matching the engine's own
        // ordering default for an unknown capability.
        let stats = stats_with(&[("term", "output"), ("odd", "not-a-stage")]);
        let rows = grouped_rows(&stats);
        assert!(
            rows.iter().any(|r| r.group == Group::PostProcess && r.kind == EntryKind::Module(0)),
            "output must be treated as post-process: {:?}",
            rows
        );
        assert!(
            rows.iter().any(|r| r.group == Group::PreProcess && r.kind == EntryKind::Module(1)),
            "an unknown position must fall into pre-process: {:?}",
            rows
        );
    }

    #[test]
    fn every_group_header_is_always_present_even_when_empty() {
        // All four stage headers must show regardless of whether any module
        // sits in them — the operator sees the full pipeline shape at a glance
        // and knows a stage exists even before any module is added to it.
        let stats = stats_with(&[("clip", "preprocess"), ("term", "postprocess")]);
        let rows = grouped_rows(&stats);
        for group in [Group::Adapters, Group::PreProcess, Group::InProcess, Group::PostProcess] {
            assert!(
                rows.iter().any(|r| r.group == group && r.kind == EntryKind::Header),
                "{group:?} header must be present even with no modules in it"
            );
        }
        // The empty IN-PROCESS group has its header but no module rows.
        assert!(!rows.iter().any(|r| r.group == Group::InProcess && matches!(r.kind, EntryKind::Module(_))));
    }

    #[test]
    fn all_group_headers_share_the_same_indent() {
        // The status column is aligned, so headers sit at the same 2-space base
        // as the module rows — no extra indent on the pipeline stages.
        for group in [Group::Engine, Group::Control, Group::Adapters, Group::PreProcess, Group::InProcess, Group::PostProcess] {
            let name = match group {
                Group::Engine => "ENGINE",
                Group::Control => "CONTROL",
                Group::Adapters => "ADAPTERS",
                Group::PreProcess => "PRE-PROCESS",
                Group::InProcess => "IN-PROCESS",
                Group::PostProcess => "POST-PROCESS",
            };
            assert_eq!(header_label(group), format!("  [{name}]"));
        }
    }

    #[test]
    fn the_engine_row_and_headers_have_no_module() {
        let stats = stats_with_modules(2);
        let rows = grouped_rows(&stats);
        // The accessor must refuse rather than hand back a neighbouring row's
        // module: `x` with a header or the engine selected would otherwise stop
        // module 0.
        let engine = rows[ENGINE_ROW];
        assert_eq!(engine.module_index(), None);
        assert_eq!(engine.module_name(&stats), None);
        assert_eq!(rows[0].module_index(), None, "the [ENGINE] header is not a module");
        assert_eq!(rows[0].module_name(&stats), None);
        // The [PRE-PROCESS] header — after [ENGINE], the engine row and the
        // [ADAPTERS] header (row 3) — found by lookup, not hardcoded.
        let pre = row_index(&rows, Group::PreProcess, EntryKind::Header).expect("[PRE-PROCESS] header");
        assert_eq!(rows[pre].module_index(), None);
        assert_eq!(rows[pre].module_name(&stats), None);
        // The row right after it is the first module, m0.
        let m0 = row_index(&rows, Group::PreProcess, EntryKind::Module(0)).expect("m0");
        assert_eq!(rows[m0].module_name(&stats), Some("m0".to_string()));
    }

    #[test]
    fn the_row_count_is_never_zero() {
        // The [ENGINE] header + engine row exist even with no modules, and
        // every stage header is present too, so an empty list still has
        // something selectable (and the old "nothing to navigate" early return
        // is gone).
        let rows = grouped_rows(&GlobalStats::default());
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0], GroupedRow { group: Group::Engine, kind: EntryKind::Header });
        assert_eq!(rows[1], GroupedRow { group: Group::Engine, kind: EntryKind::Engine });
        // The four stage headers show the full pipeline shape even with no
        // modules in them.
        for (i, group) in [Group::Adapters, Group::PreProcess, Group::InProcess, Group::PostProcess]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                rows[2 + i],
                GroupedRow { group, kind: EntryKind::Header },
                "an empty group must still get a header"
            );
        }
    }

    #[test]
    fn the_window_reports_the_engine_row_as_not_a_module() {
        let mut w = super::ModulesWindow::new();
        let stats = stats_with_modules(2);
        // Default selection is the engine row.
        assert_eq!(w.selected, ENGINE_ROW);
        assert!(!w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats), None);

        // The first module is found by lookup, not a magic number: after [ENGINE],
        // the engine row, [ADAPTERS] and [PRE-PROCESS] it sits at row 4 with
        // two pre-process modules.
        let m0 = row_index(&grouped_rows(&stats), Group::PreProcess, EntryKind::Module(0)).expect("m0");
        w.selected = m0;
        assert!(w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats), Some("m0".to_string()));

        // A group header is selectable but names no module.
        let adapters = row_index(&grouped_rows(&stats), Group::Adapters, EntryKind::Header).expect("[ADAPTERS]");
        w.selected = adapters;
        assert!(!w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats), None);
    }

    // ── selection + scroll arithmetic ─────────────────────────────────────

    #[test]
    fn navigation_skips_group_headers_and_clamps_at_both_ends() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        // rows = [ENGINE], engine, [ADAPTERS], [PRE-PROCESS], m0, m1,
        // [IN-PROCESS], [POST-PROCESS] → 8 rows, of which 3 are selectable.
        let rows = grouped_rows(&stats);
        assert_eq!(rows.len(), 8);
        assert_eq!(w.selected, ENGINE_ROW);

        // Up from the engine row: the [ENGINE] header is display-only, so the
        // selection stays on the engine row.
        w.handle_key(up(), &mut stats);
        assert_eq!(w.selected, ENGINE_ROW);
        w.handle_key(up(), &mut stats);
        assert_eq!(w.selected, ENGINE_ROW);

        // Down: the [ADAPTERS]/[PRE-PROCESS] headers are skipped, so one press
        // lands on the first module, and the walk never stops on the trailing
        // [IN-PROCESS]/[POST-PROCESS] headers.
        let m0 = row_index(&rows, Group::PreProcess, EntryKind::Module(0)).expect("m0");
        let m1 = row_index(&rows, Group::PreProcess, EntryKind::Module(1)).expect("m1");
        w.handle_key(down(), &mut stats);
        assert_eq!(w.selected, m0, "one down from the engine must land on the first module");
        assert_eq!(w.selected_module_name(&stats).as_deref(), Some("m0"));
        w.handle_key(down(), &mut stats);
        assert_eq!(w.selected, m1);
        for _ in 0..10 {
            w.handle_key(down(), &mut stats);
        }
        assert_eq!(w.selected, m1, "down must stop at the last selectable row, never on a header");
        assert!(!rows[w.selected].is_header(), "a header must never become the selected row");

        // ...and back up: straight across the headers to the engine row.
        w.handle_key(up(), &mut stats);
        assert_eq!(w.selected, m0);
        w.handle_key(up(), &mut stats);
        assert_eq!(w.selected, ENGINE_ROW);
        assert_eq!(w.selected_module_name(&stats), None);
    }

    #[test]
    fn w_and_s_navigate_the_module_list_like_k_and_j() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        let rows = grouped_rows(&stats);
        let m0 = row_index(&rows, Group::PreProcess, EntryKind::Module(0)).expect("m0");
        let m1 = row_index(&rows, Group::PreProcess, EntryKind::Module(1)).expect("m1");

        w.handle_key(key('s'), &mut stats);
        assert_eq!(w.selected, m0, "s moves down");
        w.handle_key(key('s'), &mut stats);
        assert_eq!(w.selected, m1, "s moves down again");
        w.handle_key(key('w'), &mut stats);
        assert_eq!(w.selected, m0, "w moves up");
        w.handle_key(key('w'), &mut stats);
        assert_eq!(w.selected, ENGINE_ROW, "w walks back onto the engine row");
    }

    #[test]
    fn a_shrunken_module_list_pulls_the_selection_onto_a_selectable_row() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(3);
        // Walk to the last MODULE (m2), not just the last row — the shrink
        // test is about a stale selection, so land somewhere meaningful.
        let m2 = row_index(&grouped_rows(&stats), Group::PreProcess, EntryKind::Module(2)).expect("m2");
        while w.selected < m2 {
            w.handle_key(down(), &mut stats);
        }
        assert!(w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats).as_deref(), Some("m2"));

        // The engine drops two of its modules (a module removed itself). The
        // stale selection clamps onto a HEADER, and the next press must walk
        // back to the last SELECTABLE row — the walk never settles on a header.
        stats.module_entries.truncate(1);
        w.handle_key(key('s'), &mut stats);
        let rows = grouped_rows(&stats);
        let m0 = row_index(&rows, Group::PreProcess, EntryKind::Module(0)).expect("m0");
        assert_eq!(
            w.selected, m0,
            "a shrunken list must land on the last selectable row, not a header"
        );
        w.handle_key(down(), &mut stats);
        assert_eq!(w.selected, m0, "down past the end must hold on the last selectable row");

        // With NO modules at all the only selectable row is the engine row —
        // a stale selection pulled back onto the trailing headers walks home.
        stats.module_entries.clear();
        w.handle_key(down(), &mut stats);
        assert_eq!(w.selected, ENGINE_ROW, "with no modules, the engine row is the only landing spot");
    }

    #[test]
    fn clamp_selected_keeps_a_selection_inside_the_list() {
        assert_eq!(clamp_selected(0, 4), 0);
        assert_eq!(clamp_selected(3, 4), 3);
        assert_eq!(clamp_selected(9, 4), 3);
        assert_eq!(clamp_selected(0, 1), 0);
        assert_eq!(clamp_selected(5, 1), 0);
    }

    #[test]
    fn next_selectable_skips_headers_and_clamps_at_both_ends() {
        // rows = [ENGINE](0), engine(1), [ADAPTERS](2), [PRE-PROCESS](3), m0(4),
        // m1(5), [IN-PROCESS](6), [POST-PROCESS](7) — 8 rows, 3 selectable.
        let stats = stats_with_modules(2);
        let rows = grouped_rows(&stats);
        let total = rows.len();
        let m0 = row_index(&rows, Group::PreProcess, EntryKind::Module(0)).expect("m0");
        let m1 = row_index(&rows, Group::PreProcess, EntryKind::Module(1)).expect("m1");

        // Down: engine → m0 → m1, then clamps on m1 (the trailing headers are
        // skipped, and a press at the bottom holds).
        assert_eq!(next_selectable(ENGINE_ROW, total, &rows, 1), m0);
        assert_eq!(next_selectable(m0, total, &rows, 1), m1);
        assert_eq!(next_selectable(m1, total, &rows, 1), m1);
        assert_eq!(
            next_selectable(total - 1, total, &rows, 1),
            m1,
            "down past the end must clamp on the last selectable row, not the boundary header"
        );

        // Up: m1 → m0 → engine, then clamps on the engine (the leading header
        // is skipped, and a press at the top holds).
        assert_eq!(next_selectable(m1, total, &rows, -1), m0);
        assert_eq!(next_selectable(m0, total, &rows, -1), ENGINE_ROW);
        assert_eq!(next_selectable(ENGINE_ROW, total, &rows, -1), ENGINE_ROW);
        assert_eq!(
            next_selectable(0, total, &rows, -1),
            ENGINE_ROW,
            "up from the top header must clamp on the engine row"
        );
    }

    #[test]
    fn the_module_list_keeps_a_scroll_margin() {
        // A tall viewport: the cursor moves through the middle band without
        // moving the view, and the view scrolls only once the cursor enters the
        // 3-row band at an edge (holding the cursor SCROLL_MARGIN from it).
        let visible = 20;
        let total = 100;
        // The cursor moving well inside the viewport leaves the view alone.
        assert_eq!(scroll_for(0, 0, visible, total), 0);
        assert_eq!(scroll_for(5, 0, visible, total), 0);
        // Within 3 of the bottom edge (line 17 of 0..19) the view starts to
        // scroll, keeping the cursor 3 rows above the bottom line.
        assert_eq!(scroll_for(17, 0, visible, total), 1);
        let scroll = scroll_for(18, 0, visible, total);
        assert_eq!(scroll, 2);
        assert_eq!(18, scroll + visible - 1 - 3, "cursor sits 3 above the bottom edge");
        // Coming back up, the view scrolls under the cursor once it is within 3
        // of the top.
        assert_eq!(scroll_for(2, 5, visible, total), 0);
    }

    #[test]
    fn the_scroll_keeps_the_selected_row_visible() {
        // 4 rows (engine + 3 modules) in a 2-row viewport.
        let total = 4;
        let visible = 2;
        // Engine selected, not scrolled: already visible.
        assert_eq!(scroll_for(0, 0, visible, total), 0);
        // Last row selected: scroll just enough to put it on the last line.
        assert_eq!(scroll_for(3, 0, visible, total), 2);
        // And back up to the engine: the view returns to the top, so the engine
        // row is not left stranded above a scrolled list.
        assert_eq!(scroll_for(0, 2, visible, total), 0);
        // A selection in the middle of the viewport does not move the view.
        assert_eq!(scroll_for(1, 0, visible, total), 0);
        // A stale scroll past the end is pulled back first.
        assert_eq!(scroll_for(0, 99, visible, total), 0);
    }

    #[test]
    fn the_scroll_counts_display_lines_not_rows() {
        // One module in each of the four groups: 2 engine rows + 4 group
        // headers + 4 modules, plus a blank separator before every header
        // after the first — the separators consume screen lines without being
        // rows, and the scroll must count them or a row near a group boundary
        // falls off the bottom of the viewport.
        let stats = stats_with(&[
            ("a", "input"),
            ("p", "preprocess"),
            ("i", "inprocess"),
            ("t", "postprocess"),
        ]);
        let rows = grouped_rows(&stats);
        let lines = grouped_lines(&rows);
        assert_eq!(lines.len(), rows.len() + 4, "one blank per non-engine group");
        // Every header after the first is preceded by its blank separator.
        for (i, line) in lines.iter().enumerate() {
            if let GroupedLine::Row { index } = line {
                if rows[*index].is_header() && *index > 0 {
                    assert_eq!(lines[i - 1], GroupedLine::Blank, "header at line {}", i);
                }
            }
        }
        // The last row maps to the last display line, and a scroll that keeps
        // it on screen is valid for the view.
        let last_row = rows.len() - 1;
        let last_line = grouped_selected_line(&lines, last_row);
        assert_eq!(last_line, lines.len() - 1);
        let visible = 6usize;
        let scroll = scroll_for(last_line, 0, visible, lines.len());
        assert!(
            last_line >= scroll && last_line < scroll + visible,
            "the selected row must stay inside the viewport"
        );
    }

    #[test]
    fn the_engine_row_comes_back_into_view_when_it_is_selected_again() {
        // The engine is row 1, so scrolled down it is legitimately off screen.
        // The property that matters is the round trip: drive the real window to
        // the bottom, then walk the selection back to the engine and assert the
        // list scrolled home and the engine row is actually drawn again. A
        // keep-visible that forgot the index shift would leave it stranded.
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(8);
        let (width, height) = (60u16, 16u16);

        for _ in 0..grouped_rows(&stats).len() {
            w.handle_key(down(), &mut stats);
        }
        let bottom = super::tests::render(&mut w, &stats, width, height);
        assert!(!bottom.contains("cockatiel"), "expected the list to be scrolled away from the engine:\n{}", bottom);

        while w.selected > ENGINE_ROW {
            w.handle_key(up(), &mut stats);
        }
        let screen = super::tests::render(&mut w, &stats, width, height);
        assert!(
            screen.contains("cockatiel"),
            "the engine row must be visible whenever it is the selected row:\n{}",
            screen
        );
        // ...and the first module directly below it, so the list scrolled all
        // the way home rather than leaving a gap.
        assert!(screen.contains("m0"), "the list did not scroll home:\n{}", screen);
    }

    #[test]
    fn the_selected_row_is_highlighted_wherever_the_list_is_scrolled() {
        // The cyan background is the selection, independent of what the row is
        // called: assert there is exactly one highlighted row on screen and it
        // is the selected one — for EVERY row of the grouped view, headers
        // included.
        let mut w = super::ModulesWindow::new();
        w.column_selected = None;
        let stats = stats_with_modules(8);
        let rows = grouped_rows(&stats);
        let (width, height) = (60u16, 16u16);
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        for (selected, grouped) in rows.iter().enumerate() {
            w.selected = selected;
            let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
            let colors = crate::colors::load_colors(&std::path::PathBuf::from(""));
            w.render(
                Rect::new(0, 0, width, height),
                &mut buf,
                true,
                &stats,
                &colors,
                &default_hotkeys(),
                &[],
            );
            let highlighted: Vec<String> = (0..height)
                .map(|y| -> String {
                    (0..width)
                        .filter(|x| buf[(*x, y)].bg == ratatui::style::Color::Cyan)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect()
                })
                .filter(|line: &String| !line.is_empty())
                .collect();
            assert_eq!(
                highlighted.len(),
                1,
                "expected exactly one highlighted row at selection {}: {:?}",
                selected,
                highlighted
            );
            let row: String = highlighted[0]
                .chars()
                .filter(|c| *c != ' ')
                .collect::<String>();
            let expected = match grouped.kind {
                EntryKind::Header => header_label(grouped.group).trim().to_string(),
                EntryKind::Engine => "cockatiel-engine".to_string(),
                EntryKind::Module(i) => format!("m{}", i),
            };
            assert!(
                row.contains(&expected),
                "selection {} highlighted {:?}, expected it to contain {:?}",
                selected,
                row.trim(),
                expected
            );
        }
    }

    // ── after the operator removes the engine ─────────────────────────────

    /// What the engine row shows once the TUI has forgotten its engine, and what
    /// it stops offering.
    ///
    /// The row STAYS. Two reasons, and the second is the load-bearing one: it is
    /// the record of "this TUI has no engine" (a blank list would leave the
    /// operator wondering whether the TUI is broken), and it is where they come
    /// back to — `E` on it opens the engine's `config.json`, which is how
    /// `shutdown_on_request` gets read and flipped. What must NOT survive is a
    /// connection that no longer exists, or keys whose press can only be
    /// refused.
    #[test]
    fn a_removed_engine_is_still_a_row_but_an_inert_one() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        stats.forget_engine();

        let screen = super::tests::render_with(&mut w, &stats, 220, 20, &keymap());
        // The row is there, and it says the one true thing.
        let row = screen.lines().find(|l| l.contains("cockatiel")).expect("the engine row");
        assert!(row.contains(ENGINE_REMOVED_STATUS), "row: {:?}", row);
        assert!(!row.contains("connected"), "a removed engine has no connection: {:?}", row);
        assert!(!screen.contains("PAUSED"), "a removed engine has no gate to hold:\n{}", screen);
        // The engine-sourced statistics are gone rather than frozen.
        assert!(screen.contains("(no platforms connected)"), "stale platform counts:\n{}", screen);
        // ...and the bar offers nothing that goes nowhere.
        assert_eq!(
            bar_labels(&screen),
            vec!["nav", "move", "resize", "edit", "add", "profiles", "popout"],
            "the removed engine's bar must not offer restart/detach:\n{}",
            screen
        );
        for gone in ["restart:", "detach:"] {
            assert!(!screen.contains(gone), "{} must not be advertised:\n{}", gone, screen);
        }
        // Enter still opens the config editor — the way back.
        assert!(screen.contains("edit:[enter]"), "the config editor is still the way back:\n{}", screen);
    }

    /// The removal does not move the row arithmetic. That is the reason the row
    /// is kept rather than hidden: making the engine's PRESENCE conditional
    /// would put "is there an engine" into `grouped_rows` and into every clamp,
    /// and a selection stored in the old index space would silently start
    /// naming a MODULE. With the row kept, `selected` means exactly what it
    /// meant before the removal.
    #[test]
    fn removing_the_engine_does_not_move_the_row_arithmetic() {
        let before = stats_with_modules(3);
        let mut after = before.clone();
        after.forget_engine();
        // `forget_engine` clears the module list, so the view shrinks to the
        // headers + the engine row — the engine is still its row, not gone,
        // and not demoted to a module.
        assert_eq!(grouped_rows(&before).len(), 9);
        assert_eq!(grouped_rows(&after).len(), 6);
        assert_eq!(grouped_rows(&after)[0], GroupedRow { group: Group::Engine, kind: EntryKind::Header });
        assert_eq!(grouped_rows(&after)[1], GroupedRow { group: Group::Engine, kind: EntryKind::Engine });
        assert_eq!(
            clamp_selected(8, grouped_rows(&after).len()),
            5,
            "a stale selection is pulled into range, and it lands on a header, not a module"
        );
        assert_eq!(scroll_for(0, 3, 2, grouped_lines(&grouped_rows(&after)).len()), 0);

        // And the window agrees: a selection left pointing past the end of the
        // shrunken list resolves to the ENGINE row — the one row that always
        // exists — not to a module, so the per-module actions stay refused and
        // the engine-only ones are refused by the ACTION, not by the row
        // vanishing under it.
        let mut w = super::ModulesWindow::new();
        w.selected = 8;
        assert!(!w.selection_is_module(&after));
        assert!(w.selection_is_engine(&after));
        assert_eq!(w.selected_module_name(&after), None);
        assert_eq!(w.config_editor_target(&after).map(|(_, label, _)| label), Some(ENGINE_ROW_LABEL.to_string()));
    }

    /// The engine-only keys must be refused from a MODULE row, and the window
    /// has to say which row is the engine row for the app to be able to tell.
    #[test]
    fn the_engine_row_is_recognisable_by_the_app() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        assert!(w.selection_is_engine(&stats), "row ENGINE_ROW is the engine");
        assert!(!w.selection_is_module(&stats), "…and it is not a module");
        // One down lands on the FIRST MODULE — the [ADAPTERS] and [PRE-PROCESS]
        // headers are skipped by navigation.
        w.handle_key(down(), &mut stats);
        assert!(!w.selection_is_engine(&stats));
        assert!(w.selection_is_module(&stats), "one down from the engine must land on a module");
        // A group header — reachable only by direct assignment now — is still
        // not a module, and a stale selection pulled back onto one stays that
        // way.
        let adapters = row_index(&grouped_rows(&stats), Group::Adapters, EntryKind::Header).expect("[ADAPTERS]");
        w.selected = adapters;
        assert!(!w.selection_is_engine(&stats));
        assert!(!w.selection_is_module(&stats), "a group header is not a module");
        // A window with no notion of the engine row must not claim it, or the
        // app's "act on the first known module" fallback would be one more way
        // to restart an engine nobody selected.
        let log = crate::windows::LogWindow::new();
        assert!(!log.selection_is_engine(&stats));
    }

    /// The engine row is drawn distinctly from a module row.
    #[test]
    fn the_engine_row_is_drawn_distinctly_from_a_module_row() {
        let mut w = super::ModulesWindow::new();
        let stats = stats_with_modules(2);
        let screen = super::tests::render(&mut w, &stats, 60, 24);
        let engine = screen
            .lines()
            .find(|l| l.contains("cockatiel-engine"))
            .expect("the engine row");
        // Its own status text, not a module name...
        assert!(engine.contains("connected"), "engine row: {:?}", engine);
        // ...a name no module has, and no stage tag, because it is in no stage.
        assert!(!engine.contains('['), "the engine is not in a stage: {:?}", engine);
        // The [ENGINE] section header leads the list again — the engine is now
        // one row under the group it heads.
        assert!(screen.contains("[ENGINE]"), "the [ENGINE] header is missing:\n{}", screen);
        // The modules are still there, still under their own group header.
        assert!(screen.contains("[PRE-PROCESS]"), "module group header missing:\n{}", screen);
        assert!(screen.contains("m0"), "module rows missing:\n{}", screen);
        assert!(screen.contains("m1"), "module rows missing:\n{}", screen);
    }

    // ── the action rule for the engine row ───────────────────────────────

    /// Per-module actions are REFUSED on the engine row AND on every group header,
    /// loudly, rather than falling through to a neighbouring module. The app
    /// side of this is `is_module_scoped` + `focused_selection_is_module` in
    /// main.rs; what the window owes them is a selection that says "not a
    /// module".
    #[test]
    fn a_module_action_has_no_target_on_the_engine_row() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(3);
        // The engine row names no module, so the "first known module" fallback
        // must not fire there.
        assert!(!w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats), None);

        // One down lands on the FIRST module — the [ADAPTERS] and [PRE-PROCESS]
        // headers are skipped — so the module fallback is correct there.
        w.handle_key(down(), &mut stats);
        assert!(w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats).as_deref(), Some("m0"));

        // A group header — reachable only by direct assignment, since
        // navigation skips it — still names no module.
        let adapters = row_index(&grouped_rows(&stats), Group::Adapters, EntryKind::Header).expect("[ADAPTERS]");
        w.selected = adapters;
        assert!(!w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats), None);

        // Up from the header crosses back to the engine row, still no module.
        w.handle_key(up(), &mut stats);
        assert!(!w.selection_is_module(&stats));
        assert_eq!(w.selected_module_name(&stats), None);
    }

    /// The key map the running app actually uses (defaults + the repo's
    /// `hotkey_config.json`), so the bar under test is the bar an operator sees
    /// — the file is what binds `Enter` to SelectModule.
    fn keymap() -> crate::hotkeys::HotkeyConfig {
        crate::hotkeys::load_hotkeys(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hotkey_config.json"),
        )
    }

    /// The `<command>:[<keys>]` labels a rendered hint bar actually shows.
    /// Asserting on the LABEL SET (rather than on a string built from the same
    /// helper the renderer calls) is what makes this a real check: the
    /// renderer could print the whole map and the test would still pass if it
    /// compared strings built the same way.
    fn bar_labels(screen: &str) -> Vec<String> {
        let line = screen.lines().find(|l| l.contains(":[")).unwrap_or("");
        line.split_whitespace()
            .filter_map(|tok| {
                let (label, keys) = tok.split_once(":[")?;
                // On a one-line layout the bar is drawn over the bottom border,
                // so the first token arrives glued to a box-drawing character.
                let label: String = label.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
                (!label.is_empty() && !keys.is_empty()).then_some(label)
            })
            .collect()
    }

    #[test]
    fn the_hint_bar_offers_only_engine_actions_on_the_engine_row() {
        let mut w = super::ModulesWindow::new();
        let stats = stats_with_modules(3);
        let bar = super::tests::render_with(&mut w, &stats, 220, 20, &keymap());
        // What the engine can actually do: edit its own config, START/STOP it
        // (the same keys modules use), restart it, remove it from the TUI,
        // plus the window-level keys and the global pause toggle.
        assert_eq!(
            bar_labels(&bar),
            vec!["nav", "move", "resize", "edit", "add", "profiles", "popout"],
            "engine bar:\n{}",
            bar
        );
        for gone in ["del:[", "auto:[", "live-only:[", "copy:[", "clear:[", "test:[", "start:[", "stop:[", "restart:", "detach:"] {
            assert!(
                !bar.contains(gone),
                "the engine row must not advertise {:?}:\n{}",
                gone,
                bar
            );
        }
        assert!(!bar.contains("creds:"), "the engine has no credentials form:\n{}", bar);
        assert!(bar.contains("edit:[enter]"), "engine bar:\n{}", bar);
        assert!(bar.contains("add:[N]"), "engine bar:\n{}", bar);
        assert!(bar.contains("profiles:[P]"), "engine bar:\n{}", bar);
        assert!(bar.contains("popout:[ctrl+t]"), "engine bar:\n{}", bar);
    }

    #[test]
    fn the_hint_bar_offers_the_module_actions_on_a_module_row() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(3);
        // One down from the engine lands on the first module — the [ADAPTERS]
        // and [PRE-PROCESS] headers are skipped.
        w.handle_key(down(), &mut stats);
        assert!(w.selection_is_module(&stats));
        let bar = super::tests::render_with(&mut w, &stats, 280, 20, &keymap());
        assert_eq!(
            bar_labels(&bar),
            vec!["nav", "move", "resize", "edit", "add", "test", "profiles", "copy", "del", "popout"],
            "module bar:\n{}",
            bar
        );
        assert!(bar.contains("del:[shift+backspace]"), "module bar:\n{}", bar);
        assert!(bar.contains("copy:[C]"), "module bar:\n{}", bar);
        assert!(bar.contains("test:[T]"), "module bar:\n{}", bar);
    }

    /// A group header names a stage, so its bar is the window-level keys only —
    /// no module actions (there is no module), and no engine actions (there is
    /// no engine on a header row). Navigation never lands on a header, so the
    /// bar is reached by direct assignment — the renderer still draws whatever
    /// `selected` names.
    #[test]
    fn the_hint_bar_offers_only_window_actions_on_a_group_header() {
        let mut w = super::ModulesWindow::new();
        let stats = stats_with_modules(3);
        let adapters = row_index(&grouped_rows(&stats), Group::Adapters, EntryKind::Header).expect("[ADAPTERS]");
        w.selected = adapters;
        assert!(w.selected_row(&stats).is_header());
        let bar = super::tests::render_with(&mut w, &stats, 220, 20, &keymap());
        assert_eq!(
            bar_labels(&bar),
            vec!["nav", "move", "resize", "add", "profiles", "popout"],
            "a header names no module and no engine:\n{}",
            bar
        );
        for gone in ["start:[", "del:[", "restart:", "detach:", "edit:["] {
            assert!(!bar.contains(gone), "a header must not advertise {:?}:\n{}", gone, bar);
        }
    }

    /// The pause key is a GLOBAL (nav) binding, matched before any window's own
    /// key handling, so it must keep working from every window and must not be
    /// shadowed by the modules window now that the engine row is selectable.
    #[test]
    fn old_pause_key_is_unbound_and_global_pane_keys_still_work() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        assert_eq!(w.handle_key(key('p'), &mut stats), None);
        let mut state = crate::app::AppState::new(
            crate::colors::load_colors(&std::path::PathBuf::from("")),
            default_hotkeys(),
        );
        state.tree = crate::bsp::tree_with_window(crate::bsp::ViewType::ModuleManager, Box::new(w));
        state.active_window = crate::app::WindowId::Modules;
        let p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::empty());
        assert_eq!(state.handle_global_key(p), None);
        let popout = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(state.handle_global_key(popout), Some(crate::hotkeys::Action::PopOut(String::new())));
    }

    // ── column manipulation (resize / collapse / reorder) ──────────────

    fn left() -> KeyEvent {
        KeyEvent::new(KeyCode::Left, KeyModifiers::empty())
    }

    fn right() -> KeyEvent {
        KeyEvent::new(KeyCode::Right, KeyModifiers::empty())
    }

    fn shift_left() -> KeyEvent {
        KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT)
    }

    fn shift_right() -> KeyEvent {
        KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT)
    }

    fn shift_h() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('H'), KeyModifiers::SHIFT)
    }

    #[test]
    fn enter_or_space_on_a_profile_column_toggles_that_profile() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        w.select_module_name("m0", &stats);
        w.scroll = 0;
        w.column_selected = Some(Column::Profile(super::ProfileColumn {
            name: "gaming".to_string(),
            label: "gam".to_string(),
        }));
        let expected = Some(Action::ToggleProfileMembership {
            profile: "gaming".to_string(),
            module: "m0".to_string(),
        });
        let enter = w.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats);
        assert_eq!(enter, expected, "Enter on a profile column toggles that profile");
        // Works regardless of scroll position once a column is selected.
        w.scroll = 5;
        let space = w.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty()), &mut stats);
        assert_eq!(
            space, expected,
            "Space toggles that profile even when the list is scrolled"
        );
    }

    #[test]
    fn enter_on_a_non_profile_column_falls_through() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        w.select_module_name("m0", &stats);
        w.scroll = 0;
        w.column_selected = Some(Column::Status);
        let enter = w.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats);
        assert!(
            !matches!(enter, Some(Action::ToggleProfileMembership { .. })),
            "Enter on a fixed column must not toggle membership"
        );
    }

    #[test]
    fn column_mode_starts_on_module_and_esc_leaves_it() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(1);
        // The window starts with the MODULE cell highlighted so Enter works
        // immediately.
        assert_eq!(w.column_selected, Some(Column::Module));
        w.handle_key(left(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Module), "Left holds at the first column");
        w.handle_key(right(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Status));
        w.handle_key(left(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Module));
        // Esc leaves column mode; Left re-enters at the last column.
        w.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &mut stats);
        assert_eq!(w.column_selected, None);
        w.handle_key(left(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Git));
    }

    #[test]
    fn locked_row_cannot_be_toggled_out_of_a_profile() {
        let mut w = super::ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(1);
        stats.profiles = vec![crate::db::ProfileStatus {
            name: "gaming".to_string(),
            reserved: false,
            abbr: "gam".to_string(),
            color: "#888888".to_string(),
            modules: Vec::new(),
        }];
        stats.module_entries[0].profile_locked = true;
        w.select_module_name("m0", &stats);
        w.column_selected = Some(Column::Profile(super::ProfileColumn {
            name: "gaming".to_string(),
            label: "gam".to_string(),
        }));
        let action = w.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats);
        assert!(matches!(action, Some(Action::Noop)), "no toggle for locked modules");
        assert!(
            matches!(w.dialog, Some(super::ModuleDialog::Notice { .. })),
            "a locked-module toggle attempt must open a notice popup"
        );
    }

    #[test]
    fn locked_rows_show_an_x_in_profile_columns() {
        let mut w = super::ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(1);
        stats.profiles = vec![crate::db::ProfileStatus {
            name: "gaming".to_string(),
            reserved: false,
            abbr: "gam".to_string(),
            color: "#888888".to_string(),
            modules: Vec::new(),
        }];
        stats.module_entries[0].profile_locked = true;
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 160, 34, &[]);
        assert!(
            buf.content.iter().any(|c| c.symbol() == "X"),
            "locked rows should show an X in profile columns"
        );
    }

    #[test]
    fn adapter_rows_are_toggleable_and_show_dots() {
        let mut w = super::ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(1);
        stats.profiles = vec![crate::db::ProfileStatus {
            name: "gaming".to_string(),
            reserved: false,
            abbr: "gam".to_string(),
            color: "#888888".to_string(),
            modules: Vec::new(),
        }];
        // Adapters are profile-managed again: not locked, no X.
        stats.module_entries[0].is_adapter = true;
        assert!(!stats.module_entries[0].profile_locked);
        w.select_module_name("m0", &stats);
        w.column_selected = Some(Column::Profile(super::ProfileColumn {
            name: "gaming".to_string(),
            label: "gam".to_string(),
        }));
        let action = w.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats);
        assert_eq!(
            action,
            Some(Action::ToggleProfileMembership {
                profile: "gaming".to_string(),
                module: "m0".to_string()
            }),
            "adapters toggle membership like any other module"
        );
        // Not locked => a membership dot, not an X, in the profile cell.
        stats.module_entries[0].profiles = vec!["gaming".to_string()];
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 160, 34, &[]);
        assert!(
            buf.content.iter().any(|c| c.symbol() == "●"),
            "adapter rows render a membership dot, not an X"
        );
    }

    #[test]
    fn column_selection_walks_into_profile_columns() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(1);
        stats.profiles = vec![crate::db::ProfileStatus {
            name: "gaming".to_string(),
            reserved: false,
            abbr: "gam".to_string(),
            color: "#888888".to_string(),
            modules: Vec::new(),
        }];
        assert_eq!(w.column_selected, Some(Column::Module));
        // Module -> Status -> Time -> LastContact -> Ping -> RAM.
        for _ in 0..5 {
            w.handle_key(right(), &mut stats);
        }
        assert_eq!(w.column_selected, Some(Column::Ram));
        w.handle_key(right(), &mut stats);
        assert_eq!(
            w.column_selected,
            Some(Column::Profile(super::ProfileColumn {
                name: "gaming".to_string(),
                label: "gam".to_string(),
            })),
            "Right must step into the profile column after RAM"
        );
    }

    #[test]
    fn a_and_d_select_columns_like_the_arrows() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(1);
        w.column_selected = None;
        w.handle_key(key('a'), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Git));
        w.handle_key(key('d'), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Git), "d at the last column holds position");
        // h/l aliases are gone.
        assert_eq!(w.handle_key(key('h'), &mut stats), None);
        assert_eq!(w.handle_key(key('l'), &mut stats), None);
    }

    #[test]
    fn wasd_select_columns_at_non_zero_scroll() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(3);
        w.scroll = 5;
        w.column_selected = None;
        w.handle_key(key('a'), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Git), "a selects the last column at scroll 5");
        w.handle_key(left(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Semver), "Left walks left at scroll 5");
        w.handle_key(key('d'), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Git), "d walks right at scroll 5");
        w.handle_key(left(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Semver), "Left works at scroll 5");
        w.handle_key(right(), &mut stats);
        assert_eq!(w.column_selected, Some(Column::Git), "Right works at scroll 5");

        // Row navigation moves rows independently while the column stays put.
        w.handle_key(down(), &mut stats);
        let after_down = w.selected;
        assert!(after_down > 0);
        assert_eq!(w.column_selected, Some(Column::Git), "row nav preserves the target column");
        w.handle_key(key('w'), &mut stats);
        assert!(w.selected < after_down);
        assert_eq!(w.column_selected, Some(Column::Git));

        // Esc clears column mode regardless of scroll.
        w.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &mut stats);
        assert_eq!(w.column_selected, None);

        // Column resize works at non-zero scroll once a column is selected.
        w.scroll = 7;
        w.handle_key(left(), &mut stats);
        w.handle_key(shift_right(), &mut stats);
        let min = crate::windows::module_columns::min_width(Column::Git);
        assert_eq!(w.column_widths.get(&Column::Git), Some(&(min + 1)));
        // Shift+A/D resize the highlighted column too.
        w.column_selected = Some(Column::Ram);
        w.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT), &mut stats);
        let ram_min = crate::windows::module_columns::min_width(Column::Ram);
        assert_eq!(w.column_widths.get(&Column::Ram), Some(&(ram_min + 1)));
    }

    #[test]
    fn shift_arrows_resize_and_shift_h_is_unbound() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(1);
        w.column_selected = Some(Column::Git);
        w.handle_key(shift_right(), &mut stats);
        let min = crate::windows::module_columns::min_width(Column::Git);
        assert_eq!(w.column_widths.get(&Column::Git), Some(&(min + 1)));

        // Shift+H no longer collapses (the toggle function remains for mouse).
        assert_eq!(w.handle_key(shift_h(), &mut stats), None);
        assert!(!w.collapsed.contains(&Column::Git));
        w.toggle_collapse(Column::Git);
        assert!(w.collapsed.contains(&Column::Git));
    }

    #[test]
    fn shift_left_never_shrinks_below_the_header_minimum() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(1);
        w.column_selected = Some(Column::Git);
        for _ in 0..100 {
            w.handle_key(shift_left(), &mut stats);
        }
        let min = crate::windows::module_columns::min_width(Column::Git);
        assert_eq!(w.column_widths.get(&Column::Git), Some(&min));
    }

    #[test]
    fn reorder_columns_moves_a_column_to_the_drop_position() {
        let mut w = super::ModulesWindow::new();
        w.reorder_columns(Column::Git, Column::Module);
        assert_eq!(w.column_order[0], Column::Git, "GIT must move to the front");
        assert_eq!(w.column_order[1], Column::Module, "MODULE shifts right");
        // Every fixed column is still present exactly once.
        let mut order = w.column_order.clone();
        order.sort_by(|a, b| a.header().cmp(b.header()));
        let mut expected = Column::fixed_all();
        expected.sort_by(|a, b| a.header().cmp(b.header()));
        assert_eq!(order, expected, "reorder must not drop or duplicate columns");
    }

    // ── Shift+arrows: moving a module through the pipeline ──────────────

    /// The window answers only "which module, and which direction" — the
    /// actual move (a stage jump vs an in-process reorder) is resolved by the
    /// dispatcher against the engine's config.json ordering, which the window
    /// has no access to. So a module ALWAYS emits a direction, even at a stage
    /// edge or on an adapter; the no-op lives in the resolver.
    #[test]
    fn shift_on_a_module_emits_the_direction_not_a_target_stage() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2); // all pre-process
        w.handle_key(down(), &mut stats); // m0 (headers are skipped)
        assert!(w.selection_is_module(&stats));
        assert_eq!(
            w.handle_key(shift_down(), &mut stats),
            Some(Action::MoveModuleStage("m0".to_string(), StageDirection::Later))
        );
        assert_eq!(
            w.handle_key(shift_up(), &mut stats),
            Some(Action::MoveModuleStage("m0".to_string(), StageDirection::Earlier)),
            "even a pre module at the earlier edge emits the direction; the resolver refuses it"
        );
    }

    /// The window has NOT changed the view (the dispatch owns that), so a
    /// Shift+down on a pre module still emits `Later`; the resolver turns pre +
    /// Later into a jump into in-process.
    #[test]
    fn shift_down_on_a_pre_module_emits_later_until_the_dispatch_moves_it() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(3); // all pre-process
        w.handle_key(down(), &mut stats); // m0 (headers are skipped)
        assert_eq!(
            w.handle_key(shift_down(), &mut stats),
            Some(Action::MoveModuleStage("m0".to_string(), StageDirection::Later))
        );
        // Simulate the dispatch having applied the move: the module now sits in
        // the in-process group, and Shift+up asks for the earlier direction
        // (which the resolver turns into a reorder, or a fall-out to pre).
        stats.module_entries[0].position = "inprocess".to_string();
        w.selected = grouped_rows(&stats)
            .iter()
            .position(|r| r.kind == EntryKind::Module(0))
            .expect("m0 must be in the grouped view");
        assert_eq!(
            w.handle_key(shift_up(), &mut stats),
            Some(Action::MoveModuleStage("m0".to_string(), StageDirection::Earlier))
        );
    }

    /// Post-process still emits a direction at its edge (the resolver no-ops
    /// Later), but control/adapters are a no-op in the window itself.
    #[test]
    fn shift_on_an_adapter_is_a_noop_and_a_stage_edge_emits_the_direction() {
        // A post-process module shifted down is already last; the resolver
        // refuses it. Earlier moves it into in-process.
        let mut stats = stats_with(&[("term", "postprocess")]);
        let mut w = super::ModulesWindow::new();
        w.handle_key(down(), &mut stats); // term (headers are skipped)
        assert_eq!(
            w.handle_key(shift_down(), &mut stats),
            Some(Action::MoveModuleStage("term".to_string(), StageDirection::Later))
        );
        // ...and an earlier shift-up moves it into in-process.
        assert_eq!(
            w.handle_key(shift_up(), &mut stats),
            Some(Action::MoveModuleStage("term".to_string(), StageDirection::Earlier))
        );

        // An input adapter is a fixed group: no action from the window.
        let mut stats2 = stats_with(&[("discord", "input")]);
        let mut w2 = super::ModulesWindow::new();
        w2.handle_key(down(), &mut stats2); // discord (headers are skipped)
        assert_eq!(w2.handle_key(shift_down(), &mut stats2), Some(Action::Noop));
        assert_eq!(w2.handle_key(shift_up(), &mut stats2), Some(Action::Noop));
    }

    /// Shift+W/S (the uppercase letter or the letter+SHIFT) move the module
    /// through the pipeline like Shift+Up/Down; Shift+J/K aliases are gone.
    #[test]
    fn shift_w_and_shift_s_move_through_the_pipeline() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2); // all pre-process
        w.handle_key(down(), &mut stats); // m0

        let shift_s = KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT);
        assert_eq!(
            w.handle_key(shift_s, &mut stats),
            Some(Action::MoveModuleStage("m0".to_string(), StageDirection::Later)),
            "Shift+S must move a module later, like Shift+down"
        );

        let shift_w = KeyEvent::new(KeyCode::Char('W'), KeyModifiers::SHIFT);
        assert_eq!(
            w.handle_key(shift_w, &mut stats),
            Some(Action::MoveModuleStage("m0".to_string(), StageDirection::Earlier)),
            "Shift+W must move a module earlier, like Shift+up"
        );

        let shift_j = KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT);
        assert_eq!(w.handle_key(shift_j, &mut stats), None);
    }

    /// After a stage move the cursor re-anchors onto the moved module's NEW row,
    /// so the operator is not left looking at whatever the old index now names.
    #[test]
    fn select_module_name_reanchors_the_cursor_onto_the_moved_module() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2); // m0, m1 both pre-process
        // Select m0 (row 4: [ENGINE], engine, [ADAPTERS], [PRE-PROCESS], m0).
        w.select_module_name("m0", &stats);
        assert_eq!(w.selected_module_name(&stats).as_deref(), Some("m0"));

        // Move m0 to in-process (the dispatch rewrites its position), then the
        // cursor must follow it to the in-process group.
        stats.module_entries[0].position = "inprocess".to_string();
        w.select_module_name("m0", &stats);
        assert_eq!(w.selected_module_name(&stats).as_deref(), Some("m0"));
        // Its row now sits inside the [IN-PROCESS] group, not pre-process.
        let row = w.selected_row(&stats);
        assert_eq!(row.group, Group::InProcess);

        // An unknown name leaves the selection alone.
        w.select_module_name("does-not-exist", &stats);
        assert_eq!(w.selected_module_name(&stats).as_deref(), Some("m0"));
    }

    /// Headers and the engine row name no module, so a Shift+arrow there is a
    /// no-op — but the key is still consumed, so it does not fall through to
    /// navigation or any other binding.
    #[test]
    fn shift_on_a_header_or_the_engine_row_is_a_noop() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with_modules(2);
        // Engine row.
        assert_eq!(w.handle_key(shift_down(), &mut stats), Some(Action::Noop));
        assert_eq!(w.handle_key(shift_up(), &mut stats), Some(Action::Noop));
        // A group header — reached by direct assignment, since navigation skips
        // it — is a no-op too.
        let adapters = row_index(&grouped_rows(&stats), Group::Adapters, EntryKind::Header).expect("[ADAPTERS]");
        w.selected = adapters;
        assert_eq!(w.handle_key(shift_down(), &mut stats), Some(Action::Noop));
    }

    // ── the status column ────────────────────────────────────────────────

    /// Every module's status (and the engine's) starts at the same x, so the
    /// status column reads as one vertical line instead of ragged text. The
    /// name column comes from the shared layout helper; the engine row uses the
    /// same offsets so its status lines up with the modules below it.
    #[test]
    fn the_status_column_is_aligned_across_all_rows() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("discord-adapter", "input"),
            ("clip", "preprocess"),
            ("banned-words-manager", "inprocess"),
        ]);
        stats.engine_status = "connected".to_string();
        let screen = super::tests::render(&mut w, &stats, 120, 24);
        // The status column: the left border `│` (3 UTF-8 bytes) plus the
        // layout's absolute offset for STATUS.
        let layout = layout_for(&stats, 120);
        let status_at = 3 + layout.x(&Column::Status);
        for needle in ["cockatiel-engine", "discord-adapter", "clip", "banned-words-manager"] {
            let line = screen
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{} is missing:\n{}", needle, screen));
            let col = line
                .find("connected")
                .unwrap_or_else(|| panic!("{} has no status on its line: {:?}", needle, line));
            assert_eq!(
                col, status_at,
                "the {} status must start at the status column (x={})",
                needle, status_at
            );
        }
    }

    #[test]
    fn the_ms_column_shows_rolling_averages_category_sums_and_profiles() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("banned-words", "preprocess"),
            ("language-constrainer", "inprocess"),
            ("demerit", "inprocess"),
            ("twitch-adapter", "input"),
        ]);
        // Rolling averages (ms). banned-words is sub-ms; the two in-process
        // modules sum to the category total; the adapter has none yet.
        stats.module_entries.iter_mut().for_each(|m| match m.name.as_str() {
            "banned-words" => m.avg_ms = Some(0.4),
            "language-constrainer" => m.avg_ms = Some(7.3),
            "demerit" => m.avg_ms = Some(5.2),
            "twitch-adapter" => m.avg_ms = None,
            _ => {}
        });
        // The profile column abbreviates the profile and marks membership.
        stats.profiles = vec![crate::db::ProfileStatus {
            name: "gaming".to_string(),
            reserved: false,
            abbr: "gam".to_string(),
            color: "#888888".to_string(),
            modules: vec!["language-constrainer".to_string()],
        }];
        let m = stats
            .module_entries
            .iter_mut()
            .find(|m| m.name == "language-constrainer")
            .unwrap();
        m.profiles = vec!["gaming".to_string()];
        m.active_profile = "gaming".to_string();
        m.in_active_profile = true;
        let screen = super::tests::render(&mut w, &stats, 120, 30);

        let line = |needle: &str| {
            screen
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{screen}"))
        };
        assert!(line("banned-words").contains("<1ms"), "sub-ms must render as <1ms");
        assert!(line("language-constrainer").contains("7.3ms"), "avg must render with one decimal");
        assert!(
            line("language-constrainer").contains('●'),
            "the profile membership marker must show in its column"
        );
        assert!(
            !line("demerit").contains('●'),
            "a module without the profile must not show its marker"
        );
        assert!(!line("twitch-adapter").contains("ms"), "no timing yet renders no ms");
        // Category sum: 7.3 + 5.2 = 12.5 on the in-process header.
        assert!(
            line("[IN-PROCESS]").contains("12.5ms"),
            "in-process header must show the category sum: {screen}"
        );
        // The ms is a FIXED COLUMN: every value ends at the same x (the right edge
        // of the ms column), and there is no label text next to it. Position is
        // measured from a module row (the ground truth for the column layout)
        // and the header's category sum must land at exactly the same spot.
        let lang = line("7.3ms");
        let ms_end = lang.find("7.3ms").unwrap() + "7.3ms".len();
        for needle in ["<1ms", "12.5ms"] {
            let l = line(needle);
            let end = l.find(needle).unwrap() + needle.len();
            assert_eq!(
                end, ms_end,
                "the {} value must end at the fixed ms column (x={}): {l:?}",
                needle, ms_end
            );
        }
        assert!(
            !screen.contains("category average"),
            "the header label must be removed: {screen}"
        );
    }

    /// The points-cost column shows a paid module's price and stays blank for
    /// a free one, right-aligned to a fixed column so the autostart + ms
    /// columns do not shift between rows.
    #[test]
    fn the_price_column_shows_the_per_use_cost_and_stays_aligned() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("tts-service", "postprocess"),
            ("banned-words", "preprocess"),
        ]);
        stats
            .module_entries
            .iter_mut()
            .find(|m| m.name == "tts-service")
            .unwrap()
            .price = 15;
        let screen = super::tests::render(&mut w, &stats, 120, 30);

        let line = |needle: &str| {
            screen
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{screen}"))
        };
        assert!(line("tts-service").contains("15p"), "paid module must show its price");
        assert!(
            !line("banned-words").contains("p"),
            "free module must not show a cost glyph"
        );
        // Give both modules a timing so the ms column renders identically.
        stats.module_entries.iter_mut().for_each(|m| m.avg_ms = Some(4.2));
        let screen2 = super::tests::render(&mut w, &stats, 120, 30);
        let line2 = |needle: &str| {
            screen2
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{screen2}"))
        };
        assert_eq!(
            ms_end_in(&stats, line2("tts-service")),
            ms_end_in(&stats, line2("banned-words")),
            "both rows must end at the same fixed ms column"
        );
    }

    fn ms_end_in(stats: &GlobalStats, line: &str) -> usize {
        let ms = "4.2ms";
        assert_eq!(
            line.find(ms).unwrap() + ms.len(),
            ms_column_end(stats, 120),
            "the ms must end in the TIME column: {line:?}"
        );
        line.find(ms).unwrap() + ms.len()
    }

    /// The rank-gate column shows the TIER a user needs (from the shared rank
    /// chart) and stays blank when there is no rank requirement, and it is a
    /// fixed column so the ms column does not shift between rows.
    #[test]
    fn the_rank_column_shows_the_minimum_tier_and_stays_aligned() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("tts-service", "postprocess"),
            ("language-constrainer", "inprocess"),
            ("banned-words", "preprocess"),
        ]);
        stats.module_entries.iter_mut().for_each(|m| match m.name.as_str() {
            "tts-service" => { m.min_rank = 0.9; m.avg_ms = Some(4.2); } // opal
            "language-constrainer" => { m.min_rank = 0.4; m.avg_ms = Some(4.2); } // gold
            "banned-words" => { m.min_rank = 0.0; m.avg_ms = Some(4.2); } // no gate
            _ => {}
        });
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        // The tier NAME comes from the operator-editable rank chart, so derive
        // the expected labels from it instead of hardcoding mineral names.
        let chart = crate::rank_chart::chart();
        let at_0_9 = chart.name_for_rank(0.9);
        let at_0_4 = chart.name_for_rank(0.4);
        let lowest = chart.name_for_rank(0.0);
        let line = |needle: &str| {
            screen
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{screen}"))
        };
        assert!(
            line("tts-service").contains(&format!(" {at_0_9}")),
            "0.9 -> {at_0_9}: {}",
            line("tts-service")
        );
        assert!(
            line("language-constrainer").contains(&format!(" {at_0_4}")),
            "0.4 -> {at_0_4}"
        );
        assert!(
            !line("banned-words").contains(&format!(" {lowest}")),
            "no rank gate must render blank, not the lowest tier: {}",
            line("banned-words")
        );
        // The rank column is fixed, so every row's ms still ends at the same x.
        assert_eq!(
            ms_end_in(&stats, line("tts-service")),
            ms_end_in(&stats, line("banned-words")),
            "a rank value must not shift the ms column"
        );
        assert_eq!(
            ms_end_in(&stats, line("language-constrainer")),
            ms_end_in(&stats, line("banned-words"))
        );
    }

    #[test]
    fn the_rank_column_uses_the_tier_color_not_a_fixed_yellow() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("tts-service", "postprocess"),
            ("language-constrainer", "inprocess"),
        ]);
        stats.module_entries.iter_mut().for_each(|m| {
            if m.name == "language-constrainer" {
                m.min_rank = 0.4;
            }
        });
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 120, 30, &[]);
        let chart = crate::rank_chart::chart();
        let tier = chart.name_for_rank(0.4);
        let want = chart.color_for_rank(0.4).expect("rank 0.4 must have a color");
        let mut found = None;
        for y in 0..30 {
            let row: String = (0..120).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(byte) = row.find(tier) {
                let x = row[..byte].chars().count() as u16;
                found = Some(buf[(x, y)].fg);
                break;
            }
        }
        assert_eq!(found, Some(want), "module-manager rank cell must use the chart color");
    }

    /// The engine's end-to-end latency is shown in ONE place (the engine row,
    /// with the throughput it sustains), not also on the `[ENGINE]` header.
    #[test]
    fn the_engine_latency_lives_only_on_the_engine_row() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("banned-words", "preprocess"),
            ("language-constrainer", "inprocess"),
            ("demerit", "inprocess"),
            ("tts-service", "postprocess"),
        ]);
        stats.engine_status = "connected".to_string();
        // 15.7 + 7.3 + 5.2 + 4.5 = 32.7ms total -> 60000/32.7 = 1834.8 -> 1835/min.
        stats.module_entries.iter_mut().for_each(|m| match m.name.as_str() {
            "banned-words" => m.avg_ms = Some(15.7),
            "language-constrainer" => m.avg_ms = Some(7.3),
            "demerit" => m.avg_ms = Some(5.2),
            "tts-service" => m.avg_ms = Some(4.5),
            _ => {}
        });
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        let line = |needle: &str| {
            screen
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{screen}"))
        };

        // The engine row shows the total ms only (RATE was removed).
        let engine = line("cockatiel-engine");
        assert!(engine.contains("32.7ms"), "engine row must show total latency: {engine}");

        // The [ENGINE] header shows NOTHING in the ms column (no duplicate).
        let header = line("[ENGINE]");
        assert!(
            !header.contains("ms"),
            "the engine header must not duplicate the total latency: {header}"
        );
    }

    #[test]
    fn authority_tag_maps_the_full_engine_scale() {
        assert_eq!(super::authority_tag(0), "user");
        assert_eq!(super::authority_tag(1), "sponsor");
        assert_eq!(super::authority_tag(2), "mod");
        assert_eq!(super::authority_tag(3), "admin");
        assert_eq!(super::authority_tag(4), "owner");
        assert_eq!(super::authority_tag(99), "user", "unknown falls back to user");
    }

    #[test]
    fn the_authority_tag_is_rendered_after_the_status() {
        let mut w = super::ModulesWindow::new();
        let mut stats = stats_with(&[
            ("banned-words", "preprocess"),
            ("language-constrainer", "inprocess"),
            ("tts-service", "postprocess"),
        ]);
        stats.engine_status = "connected".to_string();
        stats.module_entries.iter_mut().for_each(|m| match m.name.as_str() {
            "banned-words" => { m.authority = 0; m.avg_ms = Some(15.7); }
            "language-constrainer" => { m.authority = 2; m.avg_ms = Some(7.3); }
            "tts-service" => { m.authority = 3; m.avg_ms = Some(4.5); }
            _ => {}
        });
        let screen = super::tests::render(&mut w, &stats, 110, 30);
        let line = |needle: &str| {
            screen
                .lines()
                .find(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{screen}"))
        };
        assert!(line("banned-words").contains(" user"), "authority 0 -> user tag");
        assert!(line("language-constrainer").contains(" mod"), "authority 2 -> mod tag");
        assert!(line("tts-service").contains(" admin"), "authority 3 -> admin tag");
        // The tag is inside the fixed authority column, so the ms still lines up on
        // the SAME module row (not the group header's sum).
        let l = line("banned-words");
        assert!(l.contains(" user") && l.contains("15.7ms"), "tag + ms on the module row: {l}");
    }

    /// The ms column doubles as a heat gauge: an if/else tree colours the value
    /// by latency band, so a slowing module turns visibly alarming at the
    /// thresholds before the operator has to read the number.
    #[test]
    fn the_ms_color_bands_are_a_simple_if_else_tree() {
        use ratatui::style::Color;
        let chart = crate::rank_chart::chart();
        let band = |key: &str, fallback: Color| chart.time_color(key).unwrap_or(fallback);
        assert_eq!(ms_color(None), Color::DarkGray, "no timing is neutral");
        assert_eq!(ms_color(Some(0.0)), band("fast", Color::Blue), "<6ms is fast");
        assert_eq!(ms_color(Some(5.9)), band("fast", Color::Blue), "just under 6ms is still fast");
        assert_eq!(ms_color(Some(6.0)), band("good", Color::Green), ">=6ms flips to good");
        assert_eq!(ms_color(Some(14.9)), band("good", Color::Green), "just under 15ms is still good");
        assert_eq!(ms_color(Some(15.0)), band("warn", Color::Yellow), ">=15ms flips to warn");
        assert_eq!(ms_color(Some(99.9)), band("warn", Color::Yellow), "just under 100ms is still warn");
        assert_eq!(ms_color(Some(100.0)), band("slow", Color::Red), ">=100ms is slow");
        assert_eq!(ms_color(Some(1000.0)), band("slow", Color::Red), "well over 100ms stays slow");
    }

    // ── E: the engine's own config ───────────────────────────────────────

    #[test]
    fn the_edit_key_targets_the_engines_own_directory() {
        let mut w = super::ModulesWindow::new();
        let stats = stats_with_modules(2);
        // Engine row selected -> the engine's files. No plugin list contains
        // the engine, so this is the only way its config is reachable.
        let (target, label, dir) = w.config_editor_target(&stats).expect("engine target");
        assert_eq!(target, ConfigTarget::Engine);
        assert_eq!(label, "engine");
        assert_eq!(dir, crate::supervisor::engine_dir());
        assert!(dir.join("config.json").is_file() || dir.join(".env").is_file(),
            "the engine dir must be where its config lives: {}", dir.display());

        // A module row defers to the plugin manifest, which is where a module's
        // directory is known — the window must not guess it.
        let mut stats2 = stats.clone();
        w.selected = 4; // rows[4] is the first module (m0): [ENGINE], engine, [ADAPTERS], [PRE-PROCESS], m0.
        assert_eq!(w.config_editor_target(&stats2), None);
        // A header row names a stage, so it has no config either.
        w.selected = 2;
        assert_eq!(w.config_editor_target(&stats2), None);
        // ...and it is the engine row that is the special one, not "no modules".
        stats2.module_entries.clear();
        w.selected = 0;
        assert_eq!(w.config_editor_target(&stats2), None, "the [ENGINE] header is not the engine");
        w.selected = ENGINE_ROW;
        assert!(w.config_editor_target(&stats2).is_some());
    }

    #[test]
    fn the_engine_editor_masks_the_pin_and_saving_it_demands_a_restart() {
        // The engine's PIN is a secret in `.env`, NOT in config.json (the
        // engine's `ConfigState` documents this, and `ensure_secrets` writes
        // it there). So "edit the pin" is an `.env` edit, and it has to come
        // back out of the editor masked.
        let tmp = std::env::temp_dir().join(format!("cockatiel-engine-cfg-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            tmp.join(".env"),
            "COCKATIEL_PIN=123456\nCOCKATIEL_JWT_SECRET=s3cret\nCOCKATIEL_BIND_IP=127.0.0.1\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("config.json"),
            r#"{"port":9734,"start_paused":true,"inputs":[],"preprocessModules":[{"name":"a","priority":100}]}"#,
        )
        .unwrap();

        let mut w = super::ModulesWindow::new();
        w.start_config_editor(ConfigTarget::Engine, "engine", tmp.clone());
        assert!(w.in_editor());
        let rows = &w.editing.as_ref().unwrap().rows;

        // The PIN is a `.env` row, and every `.env` row is a secret.
        let pin = rows
            .iter()
            .find(|r| r.path.first() == Some(&super::Seg::Key("COCKATIEL_PIN".into())))
            .expect("the PIN must be an editable row");
        assert_eq!(pin.source, "env", "the PIN lives in .env, not config.json");
        assert!(pin.is_secret, "the PIN must be censored on screen");
        // The port is a config.json setting and is NOT a secret.
        let port = rows
            .iter()
            .find(|r| r.path.last() == Some(&super::Seg::Key("port".into())))
            .expect("port row");
        assert_eq!(port.source, "json");
        assert!(!port.is_secret, "a setting is not a secret");

        // On screen: the key is named, the value is not.
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 60);
        assert!(screen.contains("COCKATIEL_PIN"), "PIN key missing:\n{}", screen);
        assert!(screen.contains("*****"), "PIN not masked:\n{}", screen);
        assert!(!screen.contains("123456"), "the PIN leaked on screen:\n{}", screen);
        assert!(!screen.contains("s3cret"), "the JWT secret leaked on screen:\n{}", screen);
        assert!(screen.contains("port : 9734"), "a setting should stay visible:\n{}", screen);

        // Now actually change the PIN through the editor and save.
        let hk = default_hotkeys();
        while w.editing.as_ref().unwrap().selected
            < w.editing
                .as_ref()
                .unwrap()
                .rows
                .iter()
                .position(|r| r.path.first() == Some(&super::Seg::Key("COCKATIEL_PIN".into())))
                .unwrap()
        {
            w.editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()), &hk);
        }
        // Enter to edit, replace the PIN, then Enter to finish; Esc → confirm.
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        for _ in 0.."123456".len() {
            w.editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        }
        for c in "9999".chars() {
            w.editor_key(key(c), &hk);
        }
        w.editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        w.editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        w.editor_key(key('y'), &hk);
        assert!(!w.in_editor());

        // Written back, masked or not.
        let env = std::fs::read_to_string(tmp.join(".env")).unwrap();
        assert!(env.contains("COCKATIEL_PIN=9999"), ".env was not written: {}", env);
        // An untouched secret round-trips rather than being blanked.
        assert!(env.contains("COCKATIEL_JWT_SECRET=s3cret"), ".env lost a secret: {}", env);

        // ...and the app is told exactly which change needs a restart.
        let notes = w.take_saved_engine().expect("the engine save must report itself");
        assert_eq!(
            notes.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(),
            vec!["COCKATIEL_PIN"],
            "only the PIN changed, and it is boot-bound: {:?}",
            notes
        );
        assert_eq!(notes[0].why, super::engine_key_why("COCKATIEL_PIN"));
        // A module save is a different restart unit and must not report here.
        assert_eq!(w.take_saved_module(), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ── what needs a restart ─────────────────────────────────────────────

    #[test]
    fn the_pipeline_ordering_lists_hot_reload() {
        // The engine's config poll task (3s) pushes the pre/in/post chains into
        // the orchestrator, and `broadcast_stage` re-reads `inputs` per
        // broadcast: none of these need a restart.
        for key in ["inputs", "preprocessModules", "inprocessModules", "postprocessModules"] {
            assert_eq!(super::engine_key_reload(key), Reload::HotReload, "{}", key);
            assert!(!super::engine_key_why(key).is_empty(), "{} has no reason", key);
        }
    }

    #[test]
    fn boot_bound_settings_need_a_restart() {
        // The listener is bound once; the boot gate is read once; the secrets
        // are resolved into memory once.
        for key in ["port", "start_paused", "COCKATIEL_PIN", "COCKATIEL_JWT_SECRET"] {
            assert_eq!(super::engine_key_reload(key), Reload::NeedsRestart, "{}", key);
            assert!(!super::engine_key_why(key).is_empty(), "{} has no reason", key);
        }
    }

    #[test]
    fn an_unrecognised_key_is_deliberately_treated_as_needing_a_restart() {
        // "Not in the table" means nobody proved the running engine re-reads
        // it, not that it does. The verdict is restart because that is the safe
        // direction to be wrong in, and the reason says so rather than
        // pretending to know.
        for key in [
            "timeline_database_location",
            "max_connections",
            "handshake_timeout_secs",
            "module_probe_interval_secs",
            "module_approval_policy",
            "recovery_grace_secs",
            "something_added_next_release",
            "",
        ] {
            assert_eq!(
                super::engine_key_reload(key),
                Reload::NeedsRestart,
                "{} should default to a restart",
                key
            );
            assert_eq!(super::engine_key_why(key), super::UNKNOWN_KEY_WHY);
        }
        // ...and it is a real default, not an accident of an empty table.
        assert!(!ENGINE_CONFIG_KEYS.is_empty());
    }

    #[test]
    fn the_table_covers_every_key_it_makes_a_claim_about() {
        // Guards the "per entry, with a comment" promise: every classified key
        // carries a reason, and the hot set is EXACTLY the keys someone has
        // actually proven the running engine re-reads — the four ordering lists
        // plus `shutdown_on_request`, which the shutdown branch reads per
        // request. Anything unproven falls to NeedsRestart, so this list is the
        // whole of the "no restart needed" claim and must not grow casually.
        for entry in ENGINE_CONFIG_KEYS {
            assert!(!entry.why.trim().is_empty(), "{} has no reason", entry.key);
        }
        let hot: Vec<&str> = ENGINE_CONFIG_KEYS
            .iter()
            .filter(|k| k.reload == Reload::HotReload)
            .map(|k| k.key)
            .collect();
        assert_eq!(
            hot,
            vec![
                "inputs",
                "preprocessModules",
                "inprocessModules",
                "postprocessModules",
                "shutdown_on_request",
                "command_token",
            ]
        );
    }

    #[test]
    fn allowing_shutdown_does_not_ask_for_the_restart_it_exists_to_avoid() {
        // The flag's whole purpose is to let the operator stop the engine
        // without relaunching the stack. The engine re-reads it on every
        // request, so warning "restart the engine to apply" would tell them to
        // do the exact thing they are trying to avoid — and would be wrong.
        assert_eq!(
            super::engine_key_reload("shutdown_on_request"),
            Reload::HotReload
        );
        assert!(!super::engine_key_why("shutdown_on_request").is_empty());
    }

    #[test]
    fn only_changed_rows_become_restart_warnings() {
        // A save re-writes both files in full, so the warning has to be driven
        // by what CHANGED or it would fire on every save and mean nothing.
        let unchanged = vec![
            row("json", "port", "9734", "9734"),
            row("env", "COCKATIEL_PIN", "123456", "123456"),
        ];
        assert!(super::engine_restart_notes(&unchanged).is_empty());

        let changed = vec![
            row("json", "port", "9735", "9734"),
            row("json", "start_paused", "false", "true"),
            row("env", "COCKATIEL_JWT_SECRET", "new", "old"),
            // Hot-reload: changing it is not a restart reason.
            row("json", "preprocessModules", "b", "a"),
        ];
        let keys: Vec<String> = super::engine_restart_notes(&changed)
            .into_iter()
            .map(|n| n.key)
            .collect();
        assert_eq!(keys, vec!["port", "start_paused", "COCKATIEL_JWT_SECRET"]);
    }

    #[test]
    fn a_nested_row_is_classified_by_its_container() {
        // `inputs[0].name` is a change to `inputs`, which hot-reloads; the leaf
        // "name" is not a config key at all.
        let rows = vec![super::EditorRow {
            source: "json".to_string(),
            path: vec![
                super::Seg::Key("inputs".into()),
                super::Seg::Idx(0),
                super::Seg::Key("name".into()),
            ],
            value: "b".into(),
            cursor: 0,
            is_secret: false,
            kind: super::RowKind::Scalar,
            orig_kind: super::ValueKind::Str,
            add_base: String::new(),
            original: "a".into(),
        }];
        assert_eq!(super::edited_config_key(&rows[0]), Some("inputs"));
        assert!(super::engine_restart_notes(&rows).is_empty());

        // The same shape under a boot-bound container is a restart.
        let mut boot_bound = rows;
        boot_bound[0].path = vec![super::Seg::Key("port".into()), super::Seg::Key("x".into())];
        assert_eq!(super::edited_config_key(&boot_bound[0]), Some("port"));
    }

    #[test]
    fn a_key_with_several_rows_is_reported_once() {
        // An ordering list has one row per element; it is one setting and gets
        // one warning.
        let rows = vec![
            row("json", "preprocessModules", "b", "a"),
            row("json", "preprocessModules", "c", "a"),
            row("json", "port", "9735", "9734"),
        ];
        let notes = super::engine_restart_notes(&rows);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].key, "port");
    }

    /// A scalar editor row with a before/after value.
    fn row(source: &str, key: &str, value: &str, original: &str) -> super::EditorRow {
        super::EditorRow {
            source: source.to_string(),
            path: vec![super::Seg::Key(key.to_string())],
            value: value.to_string(),
            cursor: 0,
            is_secret: source == "env",
            kind: super::RowKind::Scalar,
            orig_kind: super::ValueKind::Str,
            add_base: String::new(),
            original: original.to_string(),
        }
    }

    // ── column allocation ───────────────────────────────────────────────

    /// The regression: a module pane at a 120-column terminal is about 82
    /// cells wide. Long names, `waiting for prompt`, a long tier, a huge price
    /// and a tiny average used to push the later columns off the edge. Every
    /// row must now stay inside the pane, with headers still over their values.
    #[test]
    fn a_narrow_pane_never_shifts_or_clips_the_module_table() {
        const NAME: &str = "long-module-name-over-22-chars";
        let mut stats = stats_with(&[(NAME, "inprocess"), ("clip", "preprocess")]);
        stats.engine_status = "connected".to_string();
        let module = stats
            .module_entries
            .iter_mut()
            .find(|m| m.name == NAME)
            .unwrap();
        module.status = "waiting for prompt".to_string();
        module.min_rank = 0.7;
        module.price = u32::MAX;
        module.avg_ms = Some(0.4);

        let width = 84u16;
        let inner = width.saturating_sub(3) as usize;
        let layout = layout_for(&stats, width);
        assert!(
            layout.used() <= inner,
            "the table allocated {} cells into a {inner}-cell pane",
            layout.used()
        );

        let screen = super::tests::render(&mut super::ModulesWindow::new(), &stats, width, 40);
        for line in screen.lines() {
            let content: String = line.chars().skip(1).take(inner).collect();
            assert!(
                module_columns::display_width(content.trim_end()) <= inner,
                "a rendered row exceeded the {inner}-cell pane: {line:?}"
            );
        }

        let header = screen
            .lines()
            .find(|l| l.contains("STATUS"))
            .expect("the STATUS header");
        let status_row = screen
            .lines()
            .find(|l| l.contains("waiting"))
            .expect("the waiting status");
        // Byte indices are misleading here (the truncation ellipsis is
        // multi-byte), so compare display-cell positions instead.
        let cells_before = |line: &str, needle: &str| {
            let at = line.find(needle).unwrap_or_else(|| panic!("{needle:?} missing: {line:?}"));
            module_columns::display_width(&line[..at])
        };
        assert_eq!(
            cells_before(header, "STATUS"),
            cells_before(status_row, "waiting"),
            "the STATUS header and the status value must start at the same x"
        );
        let tier = crate::rank_chart::chart().name_for_rank(0.7).to_string();
        let rank_needle: String = if module_columns::display_width(&tier)
            > layout.width(&Column::Rank)
        {
            tier.chars()
                .take(layout.width(&Column::Rank).saturating_sub(1))
                .collect()
        } else {
            tier
        };
        assert!(!rank_needle.is_empty(), "the chosen rank tier must be visible");
        let rank_row = screen
            .lines()
            .find(|l| l.contains(&rank_needle))
            .unwrap_or_else(|| panic!("the rank tier {rank_needle:?} is missing"));
        assert_eq!(
            cells_before(header, "RANK"),
            cells_before(rank_row, &rank_needle),
            "the RANK header and the tier value must start at the same x"
        );
        // Right-aligned values sit in exactly the cell their header sits in.
        let cell_at = |line: &str, column: &Column| -> String {
            line.chars()
                .skip(1 + layout.x(column))
                .take(layout.width(column))
                .collect()
        };
        // The cost cell may be truncated at this width, so locate the row by
        // its status and assert the value still sits in the COST column.
        assert_eq!(
            cell_at(status_row, &Column::Cost),
            layout.cell(&Column::Cost, &format!("{}p", u32::MAX)),
            "the COST value must be right-aligned in the COST column"
        );
        let time_row = screen
            .lines()
            .find(|l| l.contains("<1ms"))
            .expect("the tiny average");
        assert_eq!(
            cell_at(time_row, &Column::Time),
            layout.cell(&Column::Time, "<1ms"),
            "the TIME value must be right-aligned in the TIME column"
        );
    }

    /// On a wide pane the spare cells are handed out: the table fills the pane
    /// and every column is wider than its natural/header width.
    #[test]
    fn a_wide_pane_expands_every_column() {
        let mut stats = stats_with(&[("clip", "preprocess")]);
        stats.engine_status = "connected".to_string();
        let width = 142u16;
        let inner = width.saturating_sub(3) as usize;
        let prompts = std::collections::HashSet::new();
        let natural = super::natural_column_widths(&stats, &prompts);
        let layout = layout_for(&stats, width);
        assert_eq!(layout.used(), inner, "the table must fill the wide pane");
        for column in Column::fixed_all() {
            assert!(layout.is_visible(&column));
            let floor = natural
                .get(&column)
                .copied()
                .unwrap_or(0)
                .max(module_columns::min_width(column.clone()));
            assert!(
                layout.width(&column) > floor,
                "{column:?} did not receive spare width ({} <= {floor})",
                layout.width(&column)
            );
        }
        assert_eq!(
            module_columns::display_width(&layout.header_line()),
            inner,
            "the header must span the allocated table"
        );
        let screen = super::tests::render(&mut super::ModulesWindow::new(), &stats, width, 30);
        for line in screen.lines() {
            let content: String = line.chars().skip(1).take(inner).collect();
            assert!(module_columns::display_width(content.trim_end()) <= inner);
        }
    }

    /// Alignment is measured in terminal cells, not chars: a CJK module name
    /// is twice as wide as its char count, and the status still lines up.
    #[test]
    fn fullwidth_names_align_by_display_cells() {
        let name = "音声モジュール";
        let mut stats = stats_with(&[(name, "preprocess")]);
        stats.engine_status = "connected".to_string();
        let width = 120u16;
        let layout = layout_for(&stats, width);
        assert!(
            layout.width(&Column::Module) >= module_columns::display_width(name),
            "the module column must fit the fullwidth name"
        );
        let screen = super::tests::render(&mut super::ModulesWindow::new(), &stats, width, 30);
        let cells_before = |line: &str, needle: &str| {
            let at = line.find(needle).unwrap_or_else(|| panic!("{needle:?} missing: {line:?}"));
            module_columns::display_width(&line[..at])
        };
        let header = screen.lines().find(|l| l.contains("STATUS")).unwrap();
        let row = screen.lines().find(|l| l.contains("connected")).unwrap();
        assert_eq!(
            cells_before(header, "STATUS"),
            cells_before(row, "connected"),
            "the CJK name must not move the status column"
        );
        assert_eq!(
            cells_before(row, "connected"),
            1 + layout.x(&Column::Status),
            "status must start at the layout's cell offset after the border"
        );
    }

    /// Absurdly narrow panes must not panic or write outside their rect; the
    /// helper simply drops columns until what remains fits.
    #[test]
    fn tiny_panes_drop_columns_without_panicking() {
        let mut stats = stats_with(&[("long-module-name-over-22-chars", "preprocess")]);
        stats.engine_status = "connected".to_string();
        for width in [0u16, 1, 2, 12] {
            let _ = super::tests::render(&mut super::ModulesWindow::new(), &stats, width, 8);
            let layout = layout_for(&stats, width);
            assert!(
                layout.used() <= width.saturating_sub(3) as usize,
                "width {width}: allocated {} cells",
                layout.used()
            );
        }
    }
    #[test]
    fn enter_on_a_module_cell_maps_to_the_expected_action() {
        use crate::hotkeys::Action;
        let mut w = super::ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(1);
        stats.module_entries[0].status = "connected".to_string();
        stats.module_entries[0].live_only = false;
        stats.module_entries[0].autostart = false;
        w.select_module_name("m0", &stats);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());

        w.column_selected = Some(Column::Module);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::EditConfig("m0".to_string())));

        w.column_selected = Some(Column::Status);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::StopModule("m0".to_string())));
        stats.module_entries[0].status = "stopped".to_string();
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::StartModule("m0".to_string())));
        stats.module_entries[0].status = "building".to_string();
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::StopModule("m0".to_string())));

        w.column_selected = Some(Column::LiveOnly);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::SetLiveOnly("m0".to_string(), true)));
        stats.module_entries[0].live_only = true;
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::SetLiveOnly("m0".to_string(), false)));

        w.column_selected = Some(Column::Autostart);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::SetAutostart("m0".to_string(), true)));
        stats.module_entries[0].autostart = true;
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::SetAutostart("m0".to_string(), false)));

        w.column_selected = Some(Column::Role);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::EditModuleAuthority("m0".to_string())));
        w.column_selected = Some(Column::Rank);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::EditModuleRank("m0".to_string())));
        w.column_selected = Some(Column::Cost);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::EditModulePrice("m0".to_string())));
        w.column_selected = Some(Column::Time);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::Noop));
    }

    #[test]
    fn enter_on_engine_row_edits_config_and_toggles_status() {
        use crate::hotkeys::Action;
        let mut w = super::ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(1);
        stats.engine_status = "connected".to_string();
        stats.engine_removed = false;
        assert_eq!(w.selected, ENGINE_ROW);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());

        w.column_selected = Some(Column::Module);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::EditConfig(String::new())));
        w.column_selected = Some(Column::Status);
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::StopModule(String::new())));
        stats.engine_status = "disconnected".to_string();
        assert_eq!(w.handle_key(enter, &mut stats), Some(Action::StartModule(String::new())));
    }

    #[test]
    fn autostart_column_renders_header_and_marker() {
        let mut stats = super::tests::stats_with_modules(1);
        stats.module_entries[0].autostart = true;
        let width = 160u16;
        let layout = layout_for(&stats, width);
        let screen = super::tests::render(&mut super::ModulesWindow::new(), &stats, width, 40);
        assert!(screen.contains("AUTO"), "AUTO header missing:\n{screen}");
        let row = screen
            .lines()
            .find(|l| l.contains("m0"))
            .expect("module row");
        let cell: String = row
            .chars()
            .skip(1 + layout.x(&Column::Autostart))
            .take(layout.width(&Column::Autostart))
            .collect();
        assert_eq!(cell.trim(), "A");
    }

    #[test]
    fn add_menu_chooser_lists_options_and_dispatches() {
        use crate::hotkeys::Action;
        let mut w = super::ModulesWindow::new();
        w.open_add_menu_dialog();
        assert!(w.in_dialog());
        assert!(matches!(w.dialog, Some(super::ModuleDialog::AddMenu { selected: 0 })));
        let screen = super::tests::render_with(&mut w, &super::tests::stats_with_modules(1), 160, 40, &keymap());
        assert!(screen.contains("Local module"), "chooser missing local:\n{screen}");
        assert!(screen.contains("Remote node"), "chooser missing remote:\n{screen}");

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
        assert_eq!(w.dialog_key(enter), Some(Action::OpenModuleBrowser));
        assert!(!w.in_dialog());

        w.open_add_menu_dialog();
        assert_eq!(w.dialog_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())), Some(Action::Noop));
        assert_eq!(w.dialog_key(key('s')), Some(Action::Noop));
        assert_eq!(w.dialog_key(enter), Some(Action::OpenRemoteNodes));
        assert!(!w.in_dialog());

        w.open_add_menu_dialog();
        assert_eq!(w.dialog_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())), Some(Action::Noop));
        assert_eq!(w.dialog_key(key('w')), Some(Action::Noop));
        assert_eq!(w.dialog_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())), Some(Action::Noop));
        assert!(!w.in_dialog());
    }

    #[test]
    fn shift_backspace_deletes_the_selected_module_from_the_window() {
        use crate::hotkeys::Action;
        let mut w = super::ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(2);
        w.select_module_name("m0", &stats);
        let bs = KeyEvent::new(KeyCode::Backspace, KeyModifiers::SHIFT);
        assert_eq!(w.handle_key(bs, &mut stats), Some(Action::DeleteModule("m0".to_string())));
    }

}

#[cfg(test)]
mod browser_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ckt-browser-{}-{}", tag, uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn empty_hotkeys() -> HotkeyConfig {
        HotkeyConfig {
            global: HashMap::new(),
            window_actions: HashMap::new(),
            editor_actions: HashMap::new(),
            concise_hotkeys: true,
        }
    }

    #[test]
    fn dir_has_manifest_direct_and_one_level_only() {
        let t = scratch("manifest");

        // Direct manifest.
        let direct = t.join("direct");
        std::fs::create_dir_all(&direct).unwrap();
        std::fs::write(direct.join(MODULE_MANIFEST_FILENAME), "{}").unwrap();
        assert!(dir_has_manifest(&direct), "direct manifest");

        // A manifest two levels below `deep` is NOT a hint for `deep`, but IS a
        // hint for the intervening `deep/one`.
        let two_deep = t.join("deep").join("one").join("two");
        std::fs::create_dir_all(&two_deep).unwrap();
        std::fs::write(two_deep.join(MODULE_MANIFEST_FILENAME), "{}").unwrap();
        assert!(!dir_has_manifest(&t.join("deep")), "two levels down is not a hint");
        assert!(dir_has_manifest(&t.join("deep").join("one")), "one level peek");
        assert!(dir_has_manifest(&two_deep), "direct at the leaf");

        let empty = t.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!dir_has_manifest(&empty));

        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn browser_entries_orders_parent_dirs_files_and_classifies() {
        let t = scratch("entries");
        std::fs::create_dir_all(t.join("zeta")).unwrap();
        std::fs::create_dir_all(t.join("alpha")).unwrap();
        std::fs::write(t.join("notes.txt"), "x").unwrap();
        std::fs::write(t.join(MODULE_MANIFEST_FILENAME), "{}").unwrap();
        std::fs::write(t.join("alpha").join(MODULE_MANIFEST_FILENAME), "{}").unwrap();

        let e = browser_entries(&t);
        assert_eq!(e[0].kind, BrowserKind::Parent);
        assert_eq!(e[0].name, "../");
        assert_eq!(e[1].name, "alpha");
        assert_eq!(e[1].kind, BrowserKind::ModuleFolder);
        assert_eq!(e[2].name, "zeta");
        assert_eq!(e[2].kind, BrowserKind::Other);
        // Files sort alphabetically: "cockatiel_module_info.json" < "notes.txt".
        assert_eq!(e[3].name, MODULE_MANIFEST_FILENAME);
        assert_eq!(e[3].kind, BrowserKind::Manifest);
        assert_eq!(e[4].name, "notes.txt");
        assert_eq!(e[4].kind, BrowserKind::Other);

        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn selecting_an_outside_manifest_confirms_then_offers_move_or_link() {
        let t = scratch("flow");
        std::fs::write(t.join(MODULE_MANIFEST_FILENAME), r#"{"name":"mymod"}"#).unwrap();

        let mut w = ModulesWindow::new();
        w.open_browser(t.clone());
        let idx = w
            .browser
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .position(|e| e.kind == BrowserKind::Manifest)
            .unwrap();
        w.browser.as_mut().unwrap().selected = idx;

        let hk = empty_hotkeys();
        // Enter on the manifest -> confirm dialog (no action yet).
        let a = w.browser_key_impl(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(matches!(a, Some(Action::Noop)));
        assert!(w.browser.as_ref().unwrap().confirm.is_some());

        // The temp dir is outside the standard modules dir, so "yes" escalates
        // to the move/link choice rather than adopting in place.
        let a = w.browser_key_impl(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::empty()), &hk);
        assert!(matches!(a, Some(Action::Noop)));
        assert!(w.browser.as_ref().unwrap().relink.is_some());

        // "m" resolves to a Move adopt and closes the browser.
        let a = w.browser_key_impl(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty()), &hk);
        match a {
            Some(Action::AdoptModule(_, AdoptMode::Move)) => {}
            other => panic!("expected Move adopt, got {:?}", other),
        }
        assert!(w.browser.is_none(), "browser closes on adopt");

        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn browser_w_s_navigate_and_a_goes_to_the_parent() {
        let t = scratch("wasd");
        let sub = t.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(sub.join("child")).unwrap();

        let mut w = ModulesWindow::new();
        w.open_browser(sub.clone());
        let hk = empty_hotkeys();
        let b = w.browser.as_ref().unwrap();
        let child = b.entries.iter().position(|e| e.name == "child").unwrap();
        let parent_row = b.entries.iter().position(|e| e.name == "../").unwrap();

        // `s` moves down, `w` moves up.
        w.browser_key_impl(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::empty()), &hk);
        let selected = w.browser.as_ref().unwrap().selected;
        if child != 0 {
            assert_eq!(selected, 1, "s moves the cursor down");
        }
        w.browser_key_impl(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::empty()), &hk);
        assert_eq!(
            w.browser.as_ref().unwrap().selected,
            parent_row.min(selected.saturating_sub(1)),
            "w moves back up"
        );

        // `a` goes to the parent directory.
        w.browser_key_impl(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty()), &hk);
        assert_eq!(w.browser.as_ref().unwrap().cwd, t);

        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn browser_navigation_descends_and_goes_up() {
        let t = scratch("nav");
        let sub = t.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let mut w = ModulesWindow::new();
        w.open_browser(t.clone());
        let idx = w
            .browser
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .position(|e| e.name == "sub")
            .unwrap();
        w.browser.as_mut().unwrap().selected = idx;

        let hk = empty_hotkeys();
        // Enter on a plain directory descends.
        let a = w.browser_key_impl(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &hk);
        assert!(matches!(a, Some(Action::Noop)));
        assert_eq!(w.browser.as_ref().unwrap().cwd, sub);

        // Backspace goes back up.
        let a = w.browser_key_impl(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &hk);
        assert!(matches!(a, Some(Action::Noop)));
        assert_eq!(w.browser.as_ref().unwrap().cwd, t);

        // Esc closes the browser.
        let a = w.browser_key_impl(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk);
        assert!(matches!(a, Some(Action::Noop)));
        assert!(w.browser.is_none());

        let _ = std::fs::remove_dir_all(&t);
    }

    fn building_stats(percent: Option<u32>) -> GlobalStats {
        let mut stats = super::tests::stats_with_modules(1);
        let m = &mut stats.module_entries[0];
        m.name = "buildy".to_string();
        m.status = "building".to_string();
        m.building = true;
        m.build_percent = percent;
        stats
    }

    fn bar_cells_for(buf: &ratatui::buffer::Buffer, needle: &str) -> (usize, usize) {
        let y = (buf.area.y..buf.area.y + buf.area.height)
            .find(|&y| {
                (buf.area.x..buf.area.x + buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .contains(needle)
            })
            .unwrap_or_else(|| panic!("row containing {needle:?} not found"));
        let cells: Vec<_> = (buf.area.x..buf.area.x + buf.area.width)
            .map(|x| &buf[(x, y)])
            .filter(|c| c.symbol() == "█")
            .collect();
        let reversed = cells
            .iter()
            .filter(|c| c.modifier.contains(ratatui::style::Modifier::REVERSED))
            .count();
        (cells.len(), reversed)
    }

    #[test]
    fn building_status_bar_fills_floor_percent_of_ten_cells() {
        let mut w = ModulesWindow::new();
        for (percent, expected_reversed) in [(34u32, 3usize), (100, 10), (0, 0)] {
            let stats = building_stats(Some(percent));
            let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 160, 34, &[]);
            let needle = format!("building {percent}%");
            let (bar_cells, reversed) = bar_cells_for(&buf, &needle);
            assert_eq!(bar_cells, 10, "expected a 10-cell bar at {percent}%");
            assert_eq!(
                reversed, expected_reversed,
                "wrong number of reversed cells at {percent}%"
            );
        }
    }

    #[test]
    fn building_status_bar_with_missing_percent_falls_back_to_zero() {
        let mut w = ModulesWindow::new();
        let stats = building_stats(None);
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 160, 34, &[]);
        let (bar_cells, reversed) = bar_cells_for(&buf, "building 0%");
        assert_eq!(bar_cells, 10);
        assert_eq!(reversed, 0, "missing build_percent must render as 0%");
    }

    #[test]
    fn building_status_bar_omits_the_bar_when_the_column_is_too_narrow() {
        let mut module = super::tests::module("buildy");
        module.building = true;
        module.status = "building".to_string();
        module.build_percent = Some(34);
        let style = ratatui::style::Style::default();
        assert!(super::build_status_spans(&module, 9, style).is_none());
        let spans = super::build_status_spans(&module, 10, style).expect("10 cells fit a bar");
        let bar: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(bar, "██████████");
    }

    fn reversed_cells(buf: &ratatui::buffer::Buffer) -> usize {
        buf.content
            .iter()
            .filter(|c| c.modifier.contains(ratatui::style::Modifier::REVERSED))
            .count()
    }

    #[test]
    fn focused_column_is_inverted() {
        let mut w = ModulesWindow::new();
        let stats = super::tests::stats_with_modules(2);
        w.column_selected = Some(Column::Status);
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 160, 34, &[]);
        assert!(
            reversed_cells(&buf) > 0,
            "expected the focused column's cells to be inverted (REVERSED)"
        );
    }

    #[test]
    fn active_profile_column_is_inverted_without_column_mode() {
        let mut w = ModulesWindow::new();
        let mut stats = super::tests::stats_with_modules(2);
        stats.profiles = vec![crate::db::ProfileStatus {
            name: "not_live".to_string(),
            reserved: true,
            abbr: "off".to_string(),
            color: "#1e3a8a".to_string(),
            modules: vec!["m0".to_string()],
        }];
        stats.active_profile = "not_live".to_string();
        let m = &mut stats.module_entries[0];
        m.profiles = vec!["not_live".to_string()];
        m.active_profile = "not_live".to_string();
        m.profile_styles
            .insert("not_live".to_string(), ("off".to_string(), "#1e3a8a".to_string()));
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 160, 34, &[]);
        let inverted_bullet = buf.content.iter().any(|c| {
            c.symbol() == "●" && c.modifier.contains(ratatui::style::Modifier::REVERSED)
        });
        assert!(
            inverted_bullet,
            "the active profile's membership bullet should be inverted (REVERSED)"
        );
    }

    use crate::hotkeys::default_hotkeys;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())
    }

    fn enter_key() -> KeyEvent {
        KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())
    }

    fn esc_key() -> KeyEvent {
        KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())
    }

    fn tab_key() -> KeyEvent {
        KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())
    }

    fn backspace_key() -> KeyEvent {
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty())
    }

    fn remote_blob() -> &'static [u8] {
        br#"{
            "nodes": [
                {"node_id":"abcdef1234567890","name":"Studio","online":true,"approved":true,"pending":false,"address":"10.0.0.2:9000","placements":["Studio-tts-rs"],"instances":[{"instance_id":"i1","module_name":"Studio-tts-rs","state":"running","pid":42,"rss_bytes":1024}],"modules":["tts-rs","clip-rs"]},
                {"node_id":"deadbeef9999","name":"Spare","online":false,"approved":true,"address":"10.0.0.3:9000"}
            ],
            "pending": [
                {"node_id":"pending-123456","name":"Laptop","address":"10.0.0.4:9000"}
            ]
        }"#
    }

    fn connect_ok_blob() -> &'static [u8] {
        br#"{
            "accepted": true,
            "node_id": "node-1",
            "system_name": "Studio",
            "online": true,
            "address": "10.0.0.2:9000",
            "modules": ["tts-rs", "clip-rs"]
        }"#
    }

    /// Navigate from the node list into the action rows and select `target`.
    fn focus_panel_action(
        w: &mut ModulesWindow,
        hotkeys: &crate::hotkeys::HotkeyConfig,
        target: usize,
    ) {
        // Tab jumps from the node list into the action rows without changing
        // the selected node/pending target; j/k then move between actions.
        let action_focus = match w.dialog.as_ref() {
            Some(super::ModuleDialog::RemoteNodes(state)) => state.action_focus,
            _ => panic!("remote panel closed"),
        };
        if action_focus.is_none() {
            w.dialog_key_with_hotkeys(tab_key(), hotkeys);
        }
        let mut guard = 0;
        while guard < 32 {
            let action_focus = match w.dialog.as_ref() {
                Some(super::ModuleDialog::RemoteNodes(state)) => state.action_focus,
                _ => panic!("remote panel closed"),
            };
            match action_focus {
                Some(i) if i == target => return,
                Some(i) if i < target => {
                    w.dialog_key_with_hotkeys(key('s'), hotkeys);
                }
                Some(_) => {
                    w.dialog_key_with_hotkeys(key('w'), hotkeys);
                }
                None => {
                    w.dialog_key_with_hotkeys(tab_key(), hotkeys);
                }
            }
            guard += 1;
        }
        panic!("could not focus panel action {target}");
    }

    fn open_connect_form(w: &mut ModulesWindow, hotkeys: &crate::hotkeys::HotkeyConfig) {
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(remote_blob());
        focus_panel_action(w, hotkeys, 0);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), hotkeys),
            Some(crate::hotkeys::Action::Noop)
        );
    }

    fn open_listen_form(w: &mut ModulesWindow, hotkeys: &crate::hotkeys::HotkeyConfig) {
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(remote_blob());
        focus_panel_action(w, hotkeys, 4);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), hotkeys),
            Some(crate::hotkeys::Action::Noop)
        );
    }

    #[test]
    fn remote_nodes_panel_opens_renders_nodes_pending_actions_and_closes_on_esc() {
        use crossterm::event::KeyCode;
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        let hk = default_hotkeys();
        w.open_remote_nodes_dialog();
        assert!(w.in_dialog());
        assert!(w.wants_remote_nodes_poll());

        w.apply_remote_node_list(remote_blob());
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Remote Nodes"), "{screen}");
        assert!(screen.contains("Studio"), "{screen}");
        assert!(screen.contains("abcdef12…"), "short node id missing:\n{screen}");
        assert!(screen.contains("10.0.0.2:9000"), "{screen}");
        assert!(screen.contains("Studio-tts-rs"), "{screen}");
        assert!(screen.contains("Spare"), "{screen}");
        assert!(screen.contains("offline"), "{screen}");
        assert!(screen.contains("[PENDING APPROVAL]"), "{screen}");
        assert!(screen.contains("Laptop"), "{screen}");
        assert!(screen.contains("pending"), "{screen}");
        assert!(screen.contains("[Add Remote Node]"), "{screen}");
        assert!(screen.contains("[Refresh]"), "{screen}");
        assert!(screen.contains("[Approve Pending]"), "{screen}");
        assert!(screen.contains("[Deny Pending]"), "{screen}");
        assert!(screen.contains("[Set Listen Port]"), "{screen}");
        assert!(screen.contains("[Close]"), "{screen}");
        assert!(screen.contains("Enter activate"), "editor-style hint missing:\n{screen}");
        for old_hint in ["n add", "p listen", "m place", "u unplace", "a/enter approve", "x/d deny"] {
            assert!(!screen.contains(old_hint), "stale hint {:?} still present:\n{}", old_hint, screen);
        }
        for forbidden in ["certificate", "fingerprint", "token", "join"] {
            assert!(
                !screen.to_lowercase().contains(forbidden),
                "remote panel leaked {:?}:\n{}",
                forbidden,
                screen
            );
        }

        // Esc (the config editor's SaveExit key) closes the panel.
        assert_eq!(
            w.dialog_key_with_hotkeys(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert!(!w.in_dialog());
        assert!(!w.wants_remote_nodes_poll());
    }

    #[test]
    fn remote_nodes_render_status_icons_with_expected_colors() {
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(remote_blob());
        let buf = super::tests::render_buffer_with_prompts(&mut w, &stats, 120, 30, &[]);
        let has = |symbol: &str, color: Color| {
            buf.content
                .iter()
                .any(|c| c.symbol() == symbol && c.fg == color)
        };
        assert!(has("●", Color::Green), "online node must be green");
        assert!(has("◐", Color::Yellow), "pending node must be yellow");
        assert!(has("○", Color::DarkGray), "offline node must be dim/gray");
    }

    #[test]
    fn remote_nodes_missing_fields_are_parsed_defensively() {
        let mut w = ModulesWindow::new();
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(br#"{"nodes":[{"node_id":"n1"}],"pending":["p1"]}"#);
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 24);
        assert!(screen.contains("n1"), "{screen}");
        assert!(screen.contains("offline"), "{screen}");
        assert!(screen.contains("p1"), "{screen}");
    }

    #[test]
    fn remote_nodes_pending_approve_and_deny_via_selectable_action_rows() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(remote_blob());
        // Select the pending node (two nodes, then the pending row).
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(crate::hotkeys::Action::Noop));
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(crate::hotkeys::Action::Noop));
        // Down moves into the action rows: action 2 is Approve Pending.
        focus_panel_action(&mut w, &hk, 2);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::NodeApprove("pending-123456".to_string()))
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Approving Laptop"), "approve feedback missing:\n{screen}");
        w.set_remote_node_status("Node approved".to_string(), false);
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Node approved"), "result feedback missing:\n{screen}");

        // Action 3 is Deny Pending, same selected pending target.
        focus_panel_action(&mut w, &hk, 3);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::NodeDeny("pending-123456".to_string()))
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Denying Laptop"), "{screen}");

        // Approve/Deny on a non-pending selection is refused with a clear
        // status instead of acting on an arbitrary row.
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(remote_blob());
        focus_panel_action(&mut w, &hk, 2);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Select a pending node first"), "{screen}");
    }

    #[test]
    fn remote_nodes_connect_form_uses_editor_keys_and_has_no_module_name_input() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        open_connect_form(&mut w, &hk);
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Add Remote Node"), "{screen}");
        assert!(screen.contains("Host/IP"), "{screen}");
        assert!(screen.contains("Port"), "{screen}");
        assert!(screen.contains("Name (optional)"), "{screen}");
        assert!(screen.contains("127.0.0.1"), "default host missing:\n{screen}");
        assert!(screen.contains("[Confirm] Connect"), "{screen}");
        assert!(screen.contains("[Cancel]"), "{screen}");
        for stale in ["Modules (comma-separated)", "Start immediately", "Module name"] {
            assert!(!screen.contains(stale), "stale input {:?} present:\n{}", stale, screen);
        }

        // Focus starts on Host. Move to Port, enter edit mode with the editor
        // Commit key, type, finish with Commit again.
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(crate::hotkeys::Action::Noop));
        assert!(matches!(
            w.dialog.as_ref(),
            Some(super::ModuleDialog::RemoteNodes(super::RemoteNodesState {
                form: Some(super::RemoteNodeForm::Connect(super::ConnectForm { focus: 1, edit_mode: false, .. })),
                ..
            }))
        ));
        assert_eq!(w.dialog_key_with_hotkeys(enter_key(), &hk), Some(crate::hotkeys::Action::Noop));
        for ch in "9000".chars() {
            w.dialog_key_with_hotkeys(key(ch), &hk);
        }
        assert_eq!(w.dialog_key_with_hotkeys(enter_key(), &hk), Some(crate::hotkeys::Action::Noop));
        // Name is optional; type it through the same Enter-to-edit flow.
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        for ch in "Node A".chars() {
            w.dialog_key_with_hotkeys(key(ch), &hk);
        }
        w.dialog_key_with_hotkeys(enter_key(), &hk);

        // Missing port validation: clear port and activate the Confirm row.
        w.dialog_key_with_hotkeys(key('w'), &hk);
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        for _ in 0..4 {
            w.dialog_key_with_hotkeys(backspace_key(), &hk);
        }
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk); // Port -> Name
        w.dialog_key_with_hotkeys(key('s'), &hk); // Name -> Confirm
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Port is required"), "{screen}");
        assert!(screen.contains("Add Remote Node"), "form stays open:\n{screen}");

        // Re-enter the port, then activate the bottom [Confirm] row.
        w.dialog_key_with_hotkeys(key('w'), &hk); // back to Name
        w.dialog_key_with_hotkeys(key('w'), &hk); // back to Port
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        for ch in "9000".chars() {
            w.dialog_key_with_hotkeys(key(ch), &hk);
        }
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk); // Name
        w.dialog_key_with_hotkeys(key('s'), &hk); // Confirm
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::NodeConnect {
                host: "127.0.0.1".to_string(),
                port: 9000,
                name: "Node A".to_string(),
            })
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Connecting to 127.0.0.1:9000"), "{screen}");
    }

    #[test]
    fn remote_nodes_confirm_activation_uses_configured_editor_commit_key() {
        let mut hk = default_hotkeys();
        // Rebind editor Commit from Enter to 'e'; plain Enter must no longer
        // activate the Confirm row, and 'e' must.
        hk.editor_actions
            .remove(&KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        hk.editor_actions.insert(
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::empty()),
            crate::hotkeys::EditorAction::Commit,
        );
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        w.open_remote_nodes_dialog();
        w.apply_remote_node_list(remote_blob());
        focus_panel_action(&mut w, &hk, 0);
        // The configured Commit key ('e') opens the Connect form; plain Enter
        // must not.
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert_eq!(
            w.dialog_key_with_hotkeys(key('e'), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        // Focus port (index 1) and Commit with 'e'.
        w.dialog_key_with_hotkeys(key('s'), &hk);
        assert_eq!(
            w.dialog_key_with_hotkeys(key('e'), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        for ch in "9000".chars() {
            w.dialog_key_with_hotkeys(key(ch), &hk);
        }
        w.dialog_key_with_hotkeys(key('e'), &hk);
        // Plain Enter does nothing on the Confirm row now.
        assert_eq!(
            w.dialog_key_with_hotkeys(key('s'), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert_eq!(
            w.dialog_key_with_hotkeys(key('s'), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Add Remote Node"), "Enter must not submit:\n{screen}");
        assert_eq!(
            w.dialog_key_with_hotkeys(key('e'), &hk),
            Some(crate::hotkeys::Action::NodeConnect {
                host: "127.0.0.1".to_string(),
                port: 9000,
                name: String::new(),
            })
        );
    }

    #[test]
    fn remote_nodes_connect_response_opens_checklist_and_confirm_emits_node_add_modules() {
        use crate::hotkeys::Action;
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        w.open_remote_nodes_dialog();
        w.apply_node_connect_result(connect_ok_blob());
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Select Modules — Studio"), "{screen}");
        assert!(screen.contains("tts-rs"), "{screen}");
        assert!(screen.contains("clip-rs"), "{screen}");
        assert!(screen.contains("Studio-tts-rs"), "alias preview missing:\n{screen}");
        assert!(screen.contains("[ ] no"), "{screen}");
        assert!(screen.contains("[Confirm] Add Selected Modules"), "{screen}");
        assert!(screen.contains("[Cancel]"), "{screen}");

        // Toggle the first module on, second stays off; move to Confirm.
        assert_eq!(w.dialog_key_with_hotkeys(key(' '), &hk), Some(Action::Noop));
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(Action::Noop));
        // Plain lowercase letters do not act as custom hotkeys while the
        // checklist is open; only the editor keys navigate/toggle.
        assert_eq!(w.dialog_key_with_hotkeys(key('x'), &hk), Some(Action::Noop));
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("[x] yes"), "{screen}");
        assert!(screen.contains("[ ] no"), "{screen}");
        w.dialog_key_with_hotkeys(key('s'), &hk); // Confirm
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(Action::NodeAddModules {
                node_id: "node-1".to_string(),
                system_name: "Studio".to_string(),
                modules: vec!["tts-rs".to_string()],
                start: true,
            })
        );
        // The checklist closes; the panel stays with status feedback.
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Remote Nodes"), "{screen}");
        assert!(screen.contains("Adding remote modules"), "{screen}");
    }

    #[test]
    fn remote_nodes_checklist_toggles_with_space_and_esc_aborts() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        w.open_remote_nodes_dialog();
        w.apply_node_connect_result(connect_ok_blob());
        // Space toggles [ ] no -> [x] yes -> [ ] no.
        w.dialog_key_with_hotkeys(key(' '), &hk);
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(screen.contains("[x] yes"), "{screen}");
        w.dialog_key_with_hotkeys(key(' '), &hk);
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(!screen.contains("[x] yes"), "{screen}");
        // Esc aborts the checklist back to the panel, no action emitted.
        assert_eq!(
            w.dialog_key_with_hotkeys(esc_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert!(w.in_dialog(), "aborting the checklist keeps the panel open");
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(!screen.contains("Select Modules"), "{screen}");
        assert!(screen.contains("Remote Nodes"), "{screen}");
        // Cancel row activation also aborts.
        w.apply_node_connect_result(connect_ok_blob());
        // focus 0 -> Confirm 2 -> Cancel 3
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(screen.contains("Remote Nodes"), "{screen}");
        assert!(!screen.contains("Select Modules"), "{screen}");
    }

    #[test]
    fn remote_nodes_connect_without_inline_modules_uses_node_list_catalog() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        w.open_remote_nodes_dialog();
        w.apply_node_connect_result(
            br#"{"accepted":true,"node_id":"node-9","system_name":"Rig"}"#,
        );
        // No inline catalog: wait for node_list to report the available modules.
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        w.apply_remote_node_list(
            br#"{"nodes":[{"node_id":"node-9","name":"Rig","online":true,"available_modules":["tts-rs"]}],"pending":[]}"#,
        );
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(screen.contains("Select Modules — Rig"), "{screen}");
        assert!(screen.contains("tts-rs"), "{screen}");
    }

    #[test]
    fn remote_nodes_checklist_requires_a_selected_module() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        w.open_remote_nodes_dialog();
        w.apply_node_connect_result(connect_ok_blob());
        // focus 0 tts -> 1 clip -> 2 Confirm
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(screen.contains("Select at least one module"), "{screen}");
        assert!(screen.contains("Select Modules"), "checklist stays open:\n{screen}");
    }

    #[test]
    fn remote_nodes_form_validation_helpers() {
        assert_eq!(super::validate_remote_host("  10.0.0.1 "), Ok("10.0.0.1".to_string()));
        assert!(super::validate_remote_host("").is_err());
        assert!(super::validate_remote_host("bad host").is_err());
        assert_eq!(super::parse_remote_port(" 443 "), Ok(443));
        assert!(super::parse_remote_port("").is_err());
        assert!(super::parse_remote_port("abc").is_err());
        assert!(super::parse_remote_port("0").is_err());
        assert!(super::parse_remote_port("70000").is_err());
    }

    #[test]
    fn remote_nodes_listen_form_uses_editor_keys_and_confirm_row() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        let stats = GlobalStats::default();
        open_listen_form(&mut w, &hk);
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Set Listen Port"), "{screen}");
        assert!(screen.contains("0.0.0.0"), "default bind missing:\n{screen}");
        assert!(screen.contains("[x] yes"), "enabled default must be on:\n{screen}");
        assert!(screen.contains("[Confirm] Save"), "{screen}");
        assert!(screen.contains("[Cancel]"), "{screen}");
        for stale in ["Module name", "Modules (comma-separated)"] {
            assert!(!screen.contains(stale), "stale input {:?} present:\n{}", stale, screen);
        }

        // Confirm row with empty port: validation error, form stays open.
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(crate::hotkeys::Action::Noop));
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(crate::hotkeys::Action::Noop));
        assert_eq!(w.dialog_key_with_hotkeys(key('s'), &hk), Some(crate::hotkeys::Action::Noop));
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &stats, 120, 30);
        assert!(screen.contains("Port is required"), "{screen}");

        // Back up to Port, edit with Enter, type 9443, finish, toggle Enabled
        // off, then Confirm.
        w.dialog_key_with_hotkeys(key('w'), &hk);
        w.dialog_key_with_hotkeys(key('w'), &hk);
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        for ch in "9443".chars() {
            w.dialog_key_with_hotkeys(key(ch), &hk);
        }
        w.dialog_key_with_hotkeys(enter_key(), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk); // Enabled
        w.dialog_key_with_hotkeys(key(' '), &hk); // toggle off
        w.dialog_key_with_hotkeys(key('s'), &hk); // Confirm
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::NodeSetListen {
                node_id: "abcdef1234567890".to_string(),
                bind_addr: "0.0.0.0".to_string(),
                port: 9443,
                enabled: false,
            })
        );
    }

    #[test]
    fn remote_nodes_forms_close_with_esc_and_cancel_row_but_keep_panel_open() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        open_connect_form(&mut w, &hk);
        assert_eq!(
            w.dialog_key_with_hotkeys(esc_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert!(w.in_dialog(), "cancelling a form keeps the panel open");
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(screen.contains("Remote Nodes"), "{screen}");
        assert!(!screen.contains("Host/IP"), "{screen}");

        // Cancel row activation via the editor Commit key.
        open_connect_form(&mut w, &hk);
        // host 0 -> port 1 -> name 2 -> confirm 3 -> cancel 4
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk);
        w.dialog_key_with_hotkeys(key('s'), &hk);
        assert_eq!(
            w.dialog_key_with_hotkeys(enter_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        let screen = super::tests::render(&mut w, &GlobalStats::default(), 120, 30);
        assert!(screen.contains("Remote Nodes"), "{screen}");
        assert!(!screen.contains("Host/IP"), "{screen}");

        // A single Esc on the panel closes it.
        assert_eq!(
            w.dialog_key_with_hotkeys(esc_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert!(!w.in_dialog());
    }

    #[test]
    fn remote_nodes_panel_tab_still_navigates_form_fields_like_existing_forms() {
        let hk = default_hotkeys();
        let mut w = ModulesWindow::new();
        open_connect_form(&mut w, &hk);
        assert_eq!(
            w.dialog_key_with_hotkeys(tab_key(), &hk),
            Some(crate::hotkeys::Action::Noop)
        );
        assert!(matches!(
            w.dialog.as_ref(),
            Some(super::ModuleDialog::RemoteNodes(super::RemoteNodesState {
                form: Some(super::RemoteNodeForm::Connect(super::ConnectForm { focus: 1, .. })),
                ..
            }))
        ));
    }

    #[test]
    fn module_name_is_white_locally_and_hex_only_for_remote_aliases() {
        // Local modules stay white regardless of their manifest colour.
        assert_eq!(super::module_name_color("#7dff81", false, false), Color::White);
        assert_eq!(super::module_name_color("", false, false), Color::White);
        assert_eq!(super::module_name_color("not-hex", false, false), Color::White);
        // Only remote aliases use the quaternion colour, falling back to white.
        assert_eq!(super::module_name_color("#7dff81", false, true), Color::Rgb(125, 255, 129));
        assert_eq!(super::module_name_color("", false, true), Color::White);
        assert_eq!(super::module_name_color("not-hex", false, true), Color::White);
        // Selection stays black-on-cyan for both local and remote rows.
        assert_eq!(super::module_name_color("#7dff81", true, false), Color::Black);
        assert_eq!(super::module_name_color("#7dff81", true, true), Color::Black);
    }

    #[test]
    fn database_manager_previews_and_confirms_cleanup() {
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());
        let mut w = ModulesWindow::new();
        w.open_db_manager_dialog();
        assert!(w.in_dialog());

        // Default input is 30 days.
        assert_eq!(
            w.dialog_key(key('p')),
            Some(crate::hotkeys::Action::DbCleanupPreview(30))
        );
        // Editing the day count: clear then type 7.
        w.dialog_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        w.dialog_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        w.dialog_key(key('7'));
        assert_eq!(
            w.dialog_key(key('r')),
            Some(crate::hotkeys::Action::DbManagerRefresh)
        );
        // `e` only arms the confirmation; `y` executes.
        assert_eq!(
            w.dialog_key(key('e')),
            Some(crate::hotkeys::Action::Noop)
        );
        assert!(w.in_dialog(), "confirmation keeps the dialog open");
        assert_eq!(
            w.dialog_key(key('y')),
            Some(crate::hotkeys::Action::DbCleanup(7))
        );
        assert!(!w.in_dialog(), "executing closes the dialog");
    }
}
