//! Width-aware layout for the module-manager table.
//!
//! The table used to be drawn from fixed character widths and `format!`
//! padding, which pads but never truncates. A long module name, a
//! `waiting for prompt` status, a long rank tier, a large price or a wide
//! throughput pushed the columns after it to the right, and ratatui quietly
//! clipped the tail at the pane edge while the header stayed put.
//!
//! This module owns the columns instead: it measures with [`unicode_width`]
//! (cell width, not `chars().count()`), allocates widths from the pane, expands
//! every column into spare space, truncates each cell with a trailing `…` and
//! returns exactly-sized cells so no row can write past the pane.
//!
//! Fixed columns and per-profile columns share one [`Column`] type. Profile
//! columns are dynamic: each engine profile in `stats.profiles` becomes a
//! column this frame, keyed by name so the same profile compares equal even if
//! its display label changes.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Horizontal alignment of a column's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// One profile's dynamic column: its engine name (the identity) and the
/// display label (its abbreviation, or the first three characters of the name).
#[derive(Debug, Clone)]
pub struct ProfileColumn {
    pub name: String,
    pub label: String,
}

/// The columns of the module table: the fixed ones plus one per profile.
#[derive(Debug, Clone)]
pub enum Column {
    Module,
    Status,
    Time,
    LastContact,
    Ping,
    Ram,
    LiveOnly,
    Autostart,
    Role,
    Rank,
    Cost,
    Semver,
    Git,
    Profile(ProfileColumn),
}

impl PartialEq for Column {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Column::Profile(a), Column::Profile(b)) => a.name == b.name,
            (Column::Profile(_), _) | (_, Column::Profile(_)) => false,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }
}

impl Eq for Column {}

impl Hash for Column {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Column::Profile(p) => {
                u8::MAX.hash(state);
                p.name.hash(state);
            }
            other => std::mem::discriminant(other).hash(state),
        }
    }
}

/// The two cells every row reserves before its first column, matching the
/// list's long-standing indent.
pub const ROW_INDENT: usize = 2;

/// One separator cell between adjacent visible columns.
pub const COLUMN_GAP: usize = 1;

impl Column {
    /// The fixed columns in their historical display order, WITHOUT the
    /// grouped PROFILES column.
    pub fn fixed_all() -> Vec<Column> {
        vec![
            Column::Module,
            Column::Status,
            Column::Time,
            Column::LastContact,
            Column::Ping,
            Column::Ram,
            Column::LiveOnly,
            Column::Autostart,
            Column::Role,
            Column::Rank,
            Column::Cost,
            Column::Semver,
            Column::Git,
        ]
    }

    /// The index of a fixed column in [`FIXED_SPECS`].
    fn fixed_index(&self) -> Option<usize> {
        Some(match self {
            Column::Module => 0,
            Column::Status => 1,
            Column::Time => 2,
            Column::LastContact => 3,
            Column::Ping => 4,
            Column::Ram => 5,
            Column::LiveOnly => 6,
            Column::Autostart => 7,
            Column::Role => 8,
            Column::Rank => 9,
            Column::Cost => 10,
            Column::Semver => 11,
            Column::Git => 12,
            Column::Profile(_) => return None,
        })
    }

    fn fixed_spec(&self) -> Option<&'static ColumnSpec> {
        self.fixed_index().map(|i| &FIXED_SPECS[i])
    }

    /// This column's header label.
    pub fn header(&self) -> &str {
        match self {
            Column::Profile(p) => &p.label,
            _ => self.fixed_spec().map(|s| s.header).unwrap_or(""),
        }
    }

    /// This column's value alignment.
    pub fn align(&self) -> Align {
        match self {
            Column::Profile(_) => Align::Left,
            _ => self.fixed_spec().map(|s| s.align).unwrap_or(Align::Left),
        }
    }

    /// Relative share of spare width.
    pub fn weight(&self) -> usize {
        match self {
            Column::Profile(_) => 1,
            _ => self.fixed_spec().map(|s| s.weight).unwrap_or(1),
        }
    }

    /// The narrowest this column may become before it is dropped.
    pub fn min_width(&self) -> usize {
        match self {
            Column::Profile(p) => display_width(&p.label).max(3),
            _ => self
                .fixed_spec()
                .map(|s| s.min_width.max(display_width(s.header)))
                .unwrap_or(1),
        }
    }

    /// Drop priority: lower values are dropped first. Version metadata goes
    /// first, profile columns shortly after, and the row's identity and latency
    /// survive longest.
    fn drop_priority(&self) -> usize {
        // Higher survives longer. Profile columns are the operator's main
        // control surface for membership, so they should outlive low-value
        // metadata (git/semver/live/cost/contact/rank/ram/role) rather than
        // vanish as soon as the pane is slightly narrow.
        match self {
            Column::Git => 0,
            Column::Semver => 1,
            Column::LiveOnly => 2,
            Column::Autostart => 2,
            Column::Cost => 3,
            Column::Ping => 4,
            Column::LastContact => 5,
            Column::Rank => 6,
            Column::Ram => 7,
            Column::Role => 8,
            Column::Status => 9,
            Column::Time => 10,
            Column::Profile(_) => 11,
            Column::Module => 12,
        }
    }
}

/// One fixed column's attributes.
#[derive(Debug, Clone, Copy)]
pub struct ColumnSpec {
    /// Header label, also a hard lower bound on the column's width.
    pub header: &'static str,
    /// The narrowest this column may become before it is dropped.
    pub min_width: usize,
    /// Relative share of spare width; all weights are positive so every
    /// visible column expands when there is room.
    pub weight: usize,
    /// How values sit inside the column.
    pub align: Align,
}

/// The fixed columns' specs. `min_width` is a *content* floor; the header width
/// is folded in by [`Column::min_width`], so a header can never clip.
const FIXED_SPECS: [ColumnSpec; 13] = [
    ColumnSpec { header: "MODULE", min_width: 20, weight: 3, align: Align::Left },
    ColumnSpec { header: "STATUS", min_width: 9, weight: 2, align: Align::Left },
    ColumnSpec { header: "TIME", min_width: 6, weight: 2, align: Align::Right },
    ColumnSpec { header: "CONTACT", min_width: 4, weight: 1, align: Align::Right },
    ColumnSpec { header: "PING", min_width: 4, weight: 1, align: Align::Right },
    ColumnSpec { header: "RAM", min_width: 4, weight: 1, align: Align::Right },
    ColumnSpec { header: "LIVE", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "AUTO", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "ROLE", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "RANK", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "COST", min_width: 4, weight: 1, align: Align::Right },
    ColumnSpec { header: "SEMVER", min_width: 6, weight: 1, align: Align::Left },
    ColumnSpec { header: "GIT", min_width: 7, weight: 1, align: Align::Left },
];

/// The display width of `text` in terminal cells.
pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// The minimum width of a column: its content floor or its header, whichever
/// is wider.
pub fn min_width(column: Column) -> usize {
    column.min_width()
}

/// The natural width of a column: the widest of its header, its minimum and
/// the supplied cell contents.
pub fn natural_width<I, S>(column: Column, cells: I) -> usize
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut width = column.min_width();
    for cell in cells {
        width = width.max(display_width(cell.as_ref()));
    }
    width
}

/// Truncate `text` to at most `width` cells, appending `…` when anything was
/// removed. A wide character is never split down the middle.
fn truncated(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if display_width(text) <= width {
        return text.to_string();
    }
    if width == 1 {
        return "…".to_string();
    }
    let budget = width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cells > budget {
            break;
        }
        out.push(ch);
        used += cells;
    }
    out.push('…');
    out
}

/// Fit `text` into exactly `width` cells, truncating with `…` first and then
/// padding according to `align`. Never returns more than `width` cells.
pub fn fit(text: &str, width: usize, align: Align) -> String {
    if width == 0 {
        return String::new();
    }
    let fitted = truncated(text, width);
    let used = display_width(&fitted);
    let pad = width.saturating_sub(used);
    match align {
        Align::Left => {
            let mut out = fitted;
            out.push_str(&" ".repeat(pad));
            out
        }
        Align::Right => {
            let mut out = " ".repeat(pad);
            out.push_str(&fitted);
            out
        }
    }
}

/// Operator overrides for one frame's table layout: which columns are collapsed
/// and any manual width overrides. The column order is carried separately by
/// the window because profile columns are injected per frame.
#[derive(Debug, Clone, Default)]
pub struct ColumnOverrides {
    /// Columns collapsed to a `*` header with blank cells.
    pub collapsed: HashSet<Column>,
    /// Manual width overrides from shift+left/right (absent = natural width).
    pub widths: HashMap<Column, usize>,
}

/// The allocated widths and offsets of the module table for one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnLayout {
    widths: HashMap<Column, usize>,
    offsets: HashMap<Column, usize>,
    visible: HashSet<Column>,
    used: usize,
    order: Vec<Column>,
    collapsed: HashSet<Column>,
}

impl ColumnLayout {
    /// Build a layout for a pane of `avail` cells. `columns` is the full,
    /// ordered set (fixed plus profile columns) for this frame; `natural` holds
    /// each column's measured width.
    ///
    /// If the natural widths fit, every visible column is expanded by weight
    /// until the table fills the pane. If they do not, columns shrink toward
    /// their minimums. Only when even those minimums cannot fit are columns
    /// dropped, lowest priority first.
    pub fn new(
        avail: usize,
        columns: Vec<Column>,
        natural: &HashMap<Column, usize>,
        overrides: &ColumnOverrides,
    ) -> Self {
        let order = columns;
        let mut visible: HashSet<Column> = order.iter().cloned().collect();
        let mut widths: HashMap<Column, usize> = HashMap::new();
        let mut floor: HashMap<Column, usize> = HashMap::new();
        let mut pinned: HashSet<Column> = HashSet::new();

        for column in &order {
            if overrides.collapsed.contains(column) {
                // A collapsed column is two cells wide — the first letter of
                // its header plus `*` — never expands, and ignores its spec's
                // minimum.
                floor.insert(column.clone(), 2);
                widths.insert(column.clone(), 2);
                pinned.insert(column.clone());
            } else if let Some(w) = overrides.widths.get(column) {
                // A manual override is a fixed floor: shift+left clamps at the
                // spec minimum, shift+right grows past the natural width.
                let f = (*w).max(column.min_width());
                floor.insert(column.clone(), f);
                widths.insert(column.clone(), f);
                pinned.insert(column.clone());
            } else {
                let f = column.min_width();
                floor.insert(column.clone(), f);
                let w = natural.get(column).copied().unwrap_or(0).max(f);
                widths.insert(column.clone(), w);
            }
        }

        loop {
            let visible_list: Vec<Column> =
                order.iter().filter(|c| visible.contains(*c)).cloned().collect();
            if visible_list.is_empty() {
                return Self::empty(order, overrides.collapsed.clone());
            }
            let overhead = ROW_INDENT + COLUMN_GAP * visible_list.len().saturating_sub(1);
            let budget = avail.saturating_sub(overhead);
            let min_sum: usize = visible_list
                .iter()
                .map(|c| floor.get(c).copied().unwrap_or(0))
                .sum();

            if min_sum > budget {
                // Still too wide even at minimums: drop the next column and
                // re-evaluate (the lost gap gives one cell back too).
                let mut drop_choice: Option<(usize, Column)> = None;
                for c in &order {
                    if !visible.contains(c) {
                        continue;
                    }
                    let p = c.drop_priority();
                    match &drop_choice {
                        Some((best, _)) if *best <= p => {}
                        _ => drop_choice = Some((p, c.clone())),
                    }
                }
                if let Some((_, column)) = drop_choice {
                    visible.remove(&column);
                    continue;
                }
                return Self::empty(order, overrides.collapsed.clone());
            }

            let natural_sum: usize = visible_list
                .iter()
                .map(|c| widths.get(c).copied().unwrap_or(0))
                .sum();
            if natural_sum <= budget {
                expand(&mut widths, &visible_list, &pinned, budget - natural_sum);
            } else {
                shrink(
                    &mut widths,
                    &visible_list,
                    &pinned,
                    &floor,
                    natural_sum - budget,
                );
            }
            break;
        }

        let offsets = offsets_for(&order, &visible, &widths);
        let used = used_for(&visible, &widths);
        Self {
            widths,
            offsets,
            visible,
            used,
            order,
            collapsed: overrides.collapsed.clone(),
        }
    }

    fn empty(order: Vec<Column>, collapsed: HashSet<Column>) -> Self {
        Self {
            widths: HashMap::new(),
            offsets: HashMap::new(),
            visible: HashSet::new(),
            used: 0,
            order,
            collapsed,
        }
    }

    /// Whether `column` survived the allocation.
    pub fn is_visible(&self, column: &Column) -> bool {
        self.visible.contains(column)
    }

    /// The allocated width of `column` (0 when it was dropped).
    pub fn width(&self, column: &Column) -> usize {
        self.widths.get(column).copied().unwrap_or(0)
    }

    /// The cell offset of `column` from the start of the row (0 when dropped).
    pub fn x(&self, column: &Column) -> usize {
        self.offsets.get(column).copied().unwrap_or(0)
    }

    /// The total cells the table fills, including indent and gaps.
    pub fn used(&self) -> usize {
        self.used
    }

    /// Visible columns in display order, with their offsets and widths.
    pub fn columns(&self) -> impl Iterator<Item = (Column, usize, usize)> + '_ {
        self.order.iter().filter_map(move |column| {
            if self.visible.contains(column) {
                Some((
                    column.clone(),
                    self.x(column),
                    self.width(column),
                ))
            } else {
                None
            }
        })
    }

    /// Fit one cell into its column. A collapsed column abbreviates the value
    /// to its first character instead of hiding it.
    pub fn cell(&self, column: &Column, text: &str) -> String {
        if self.collapsed.contains(column) {
            return text.chars().next().map(|c| c.to_string()).unwrap_or_default();
        }
        fit(text, self.width(column), column.align())
    }

    /// The header row, ready to render as one line. A collapsed column shows
    /// its first letter followed by `*` (e.g. `R*` for RAM) instead of the full
    /// label.
    pub fn header_line(&self) -> String {
        if self.used == 0 {
            return String::new();
        }
        let mut out = " ".repeat(ROW_INDENT);
        let mut first = true;
        for (column, _, _) in self.columns() {
            if !first {
                out.push(' ');
            }
            first = false;
            if self.collapsed.contains(&column) {
                out.push(column.header().chars().next().unwrap_or(' '));
                out.push('*');
            } else {
                out.push_str(&self.cell(&column, column.header()));
            }
        }
        out
    }

    /// The free cells between `left` and `right`, starting just after the
    /// separator that follows `left` and ending just before the separator
    /// that precedes `right`. Used for the engine's PAUSED/BLOCKED badge.
    pub fn span_between(&self, left: &Column, right: &Column) -> (usize, usize) {
        if !self.is_visible(left) {
            return (0, 0);
        }
        let start = self.x(left) + self.width(left) + COLUMN_GAP;
        let end = if self.is_visible(right) {
            self.x(right).saturating_sub(COLUMN_GAP)
        } else {
            self.used
        };
        (start, end.saturating_sub(start))
    }

    /// The span a group header's name may fill: from the row start up to the
    /// TIME column (or the whole row when TIME was dropped).
    pub fn header_name_span(&self) -> (usize, usize) {
        if self.used == 0 {
            return (0, 0);
        }
        let time = Column::Time;
        if self.is_visible(&time) {
            (0, self.x(&time).saturating_sub(COLUMN_GAP))
        } else {
            (0, self.used)
        }
    }
}

/// Distribute `spare` cells across visible, non-pinned columns by weight. When
/// there is enough for one cell each, every flexible column gets that first
/// (the literal "expand all columns"), then the rest is split by weight with
/// the integer remainder going to the earliest columns.
fn expand(
    widths: &mut HashMap<Column, usize>,
    visible: &[Column],
    pinned: &HashSet<Column>,
    mut spare: usize,
) {
    let flexible: Vec<&Column> = visible.iter().filter(|c| !pinned.contains(*c)).collect();
    if flexible.is_empty() {
        return;
    }
    if spare >= flexible.len() {
        for c in &flexible {
            if let Some(w) = widths.get_mut(*c) {
                *w += 1;
            }
        }
        spare -= flexible.len();
    }
    if spare == 0 {
        return;
    }

    let total_weight: usize = flexible.iter().map(|c| c.weight()).sum::<usize>().max(1);
    let mut remainders: Vec<(usize, usize)> = Vec::with_capacity(flexible.len());
    let mut handed_out = 0usize;
    for (i, c) in flexible.iter().enumerate() {
        let weight = c.weight();
        let share = spare * weight / total_weight;
        if let Some(w) = widths.get_mut(*c) {
            *w += share;
        }
        handed_out += share;
        remainders.push((spare * weight % total_weight, i));
    }
    // Largest remainder first; the flexible position breaks ties deterministically.
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for &(_, i) in remainders.iter().take(spare - handed_out) {
        if let Some(w) = widths.get_mut(flexible[i]) {
            *w += 1;
        }
    }
}

/// Shrink `deficit` cells from visible, non-pinned columns, one cell at a time,
/// always taking from the column with the most weighted headroom. Deterministic
/// ties go to the earlier column.
fn shrink(
    widths: &mut HashMap<Column, usize>,
    visible: &[Column],
    pinned: &HashSet<Column>,
    floor: &HashMap<Column, usize>,
    mut deficit: usize,
) {
    while deficit > 0 {
        let mut best: Option<(usize, usize, &Column)> = None;
        for (pos, c) in visible.iter().enumerate() {
            if pinned.contains(c) {
                continue;
            }
            let w = widths.get(c).copied().unwrap_or(0);
            let f = floor.get(c).copied().unwrap_or(0);
            if w <= f {
                continue;
            }
            let score = (w - f) * c.weight();
            match best {
                Some((best_score, _, _)) if best_score >= score => {}
                _ => best = Some((score, pos, c)),
            }
        }
        let Some((_, _, column)) = best else {
            break;
        };
        if let Some(w) = widths.get_mut(column) {
            *w -= 1;
        }
        deficit -= 1;
    }
}

fn offsets_for(
    order: &[Column],
    visible: &HashSet<Column>,
    widths: &HashMap<Column, usize>,
) -> HashMap<Column, usize> {
    let mut offsets = HashMap::new();
    let mut x = ROW_INDENT;
    let mut first = true;
    for column in order {
        if !visible.contains(column) {
            continue;
        }
        if !first {
            x += COLUMN_GAP;
        }
        first = false;
        offsets.insert(column.clone(), x);
        x += widths.get(column).copied().unwrap_or(0);
    }
    offsets
}

fn used_for(visible: &HashSet<Column>, widths: &HashMap<Column, usize>) -> usize {
    let count = visible.len();
    if count == 0 {
        return 0;
    }
    ROW_INDENT
        + COLUMN_GAP * count.saturating_sub(1)
        + visible
            .iter()
            .map(|c| widths.get(c).copied().unwrap_or(0))
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn natural(module: usize, status: usize) -> HashMap<Column, usize> {
        let mut n = HashMap::new();
        n.insert(Column::Module, module);
        n.insert(Column::Status, status);
        n
    }

    fn profile(name: &str, label: &str) -> Column {
        Column::Profile(ProfileColumn { name: name.to_string(), label: label.to_string() })
    }

    #[test]
    fn fit_pads_and_truncates_to_exact_cells() {
        assert_eq!(fit("abc", 5, Align::Left), "abc  ");
        assert_eq!(fit("abc", 5, Align::Right), "  abc");
        assert_eq!(fit("abcdef", 4, Align::Left), "abc…");
        assert_eq!(fit("abcdef", 4, Align::Right), "abc…");
        assert_eq!(fit("", 3, Align::Left), "   ");
        assert_eq!(fit("abc", 0, Align::Left), "");
        assert_eq!(fit("abc", 1, Align::Left), "…");
    }

    #[test]
    fn fit_uses_display_cells_not_chars() {
        let cjk = "音声"; // two chars, four cells
        assert_eq!(display_width(cjk), 4);
        let fitted = fit(cjk, 3, Align::Left);
        assert_eq!(display_width(&fitted), 3);
        assert!(fitted.ends_with('…'));
        let padded = fit(cjk, 6, Align::Right);
        assert_eq!(display_width(&padded), 6);
        assert!(padded.ends_with(cjk));
    }

    #[test]
    fn natural_width_counts_headers_mins_and_wide_cells() {
        assert_eq!(natural_width(Column::Module, ["a", "音声"]), 20);
        assert_eq!(natural_width(Column::LiveOnly, ["L"]), 4);
        assert_eq!(natural_width(Column::Status, ["waiting for prompt"]), 18);
        assert_eq!(natural_width(profile("gaming", "gam"), ["●"]), 3);
    }

    #[test]
    fn a_wide_pane_expands_every_column_to_fill_it() {
        let n = natural(16, 9);
        let layout = ColumnLayout::new(120, Column::fixed_all(), &n, &ColumnOverrides::default());
        assert_eq!(layout.used(), 120, "the table must fill the pane");
        for column in Column::fixed_all() {
            assert!(layout.is_visible(&column));
            assert!(
                layout.width(&column) > natural_width(column.clone(), std::iter::empty::<&str>()),
                "{column:?} did not expand"
            );
        }
    }

    #[test]
    fn columns_follow_the_operator_order_and_version_floors() {
        assert_eq!(Column::Semver.header(), "SEMVER");
        assert_eq!(Column::Git.header(), "GIT");
        assert_eq!(min_width(Column::Semver), 6);
        assert_eq!(min_width(Column::Git), 7);
        assert_eq!(
            Column::fixed_all(),
            vec![
                Column::Module,
                Column::Status,
                Column::Time,
                Column::LastContact,
                Column::Ping,
                Column::Ram,
                Column::LiveOnly,
                Column::Autostart,
                Column::Role,
                Column::Rank,
                Column::Cost,
                Column::Semver,
                Column::Git,
            ]
        );
        assert_eq!(Column::LastContact.header(), "CONTACT");
        assert_eq!(Column::Ping.header(), "PING");
        assert_eq!(Column::Ping.min_width(), 4);
        assert_eq!(Column::Ram.header(), "RAM");
    }

    #[test]
    fn profile_columns_outlive_low_value_metadata_when_tight() {
        let mut columns = Column::fixed_all();
        let at = columns.iter().position(|c| c == &Column::Ram).unwrap() + 1;
        let profile = Column::Profile(ProfileColumn {
            name: "gaming".to_string(),
            label: "gam".to_string(),
        });
        columns.insert(at, profile.clone());
        let mut natural = std::collections::HashMap::new();
        for c in &columns {
            natural.insert(c.clone(), min_width(c.clone()));
        }
        // A pane too narrow for every minimum: low-value metadata must drop
        // before the profile column does.
        let layout = ColumnLayout::new(60, columns, &natural, &ColumnOverrides::default());
        assert!(layout.is_visible(&profile), "profile column must survive");
        assert!(!layout.is_visible(&Column::Git), "GIT dereferences first");
    }

    #[test]
    fn profile_columns_are_keyed_by_name_not_label() {
        assert_eq!(profile("gaming", "gam"), profile("gaming", "GAMING"));
        assert_ne!(profile("gaming", "gam"), profile("music", "gam"));
        assert_ne!(profile("gaming", "gam"), Column::Module);
        assert_eq!(profile("gaming", "gam").header(), "gam");
        assert_eq!(profile("gaming", "").min_width(), 3);
    }

    #[test]
    fn a_profile_column_appears_after_ram() {
        let mut cols = Column::fixed_all();
        let pos = cols.iter().position(|c| c == &Column::Ram).unwrap() + 1;
        cols.insert(pos, profile("gaming", "gam"));
        let layout = ColumnLayout::new(200, cols, &natural(16, 9), &ColumnOverrides::default());
        let order: Vec<Column> = layout.columns().map(|(c, _, _)| c).collect();
        assert_eq!(order[pos], profile("gaming", "gam"));
        assert_eq!(order[pos - 1], Column::Ram);
        assert_eq!(order[pos + 1], Column::LiveOnly);
    }

    #[test]
    fn drop_order_spends_the_version_columns_before_the_row_identity() {
        let layout = ColumnLayout::new(
            40,
            Column::fixed_all(),
            &natural(30, 20),
            &ColumnOverrides::default(),
        );
        assert!(!layout.is_visible(&Column::Git), "GIT goes first");
        assert!(!layout.is_visible(&Column::Semver), "SEMVER goes next");
        assert!(layout.is_visible(&Column::Module), "MODULE survives longest");
        assert!(layout.used() <= 40);
    }

    #[test]
    fn profile_columns_survive_a_narrow_pane() {
        let mut cols = Column::fixed_all();
        let at = cols.iter().position(|c| c == &Column::Ram).unwrap() + 1;
        cols.insert(at, profile("gaming", "gam"));
        let layout = ColumnLayout::new(70, cols, &natural(30, 20), &ColumnOverrides::default());
        assert!(
            layout.is_visible(&profile("gaming", "gam")),
            "profile columns should outlive low-value metadata"
        );
        assert!(!layout.is_visible(&Column::Git), "GIT drops first");
        assert!(layout.used() <= 70);
    }

    #[test]
    fn a_narrow_pane_shrinks_to_minimums_before_dropping() {
        let n = natural(30, 20);
        let layout = ColumnLayout::new(110, Column::fixed_all(), &n, &ColumnOverrides::default());
        assert!(layout.used() <= 110);
        for column in Column::fixed_all() {
            assert!(
                layout.is_visible(&column),
                "{column:?} was dropped too early"
            );
            assert!(layout.width(&column) >= min_width(column.clone()));
        }
        assert!(Column::fixed_all()
            .iter()
            .any(|c| layout.width(c) == min_width(c.clone())));
    }

    #[test]
    fn tiny_widths_never_overflow_or_panic() {
        for avail in [0usize, 1, 2, 3, 5, 8, 12] {
            let layout =
                ColumnLayout::new(avail, Column::fixed_all(), &natural(40, 30), &ColumnOverrides::default());
            assert!(layout.used() <= avail, "avail {avail} used {}", layout.used());
            for column in Column::fixed_all() {
                if layout.is_visible(&column) {
                    assert!(layout.x(&column) + layout.width(&column) <= layout.used());
                }
            }
            let _ = layout.header_line();
            let _ = layout.span_between(&Column::Status, &Column::Time);
            let _ = layout.header_name_span();
        }
    }

    #[test]
    fn header_offsets_match_row_cells() {
        let layout = ColumnLayout::new(
            100,
            Column::fixed_all(),
            &natural(30, 18),
            &ColumnOverrides::default(),
        );
        let header = layout.header_line();
        assert_eq!(display_width(&header), layout.used());
        let at = layout.x(&Column::Status);
        let before: String = header.chars().take(at).collect();
        assert_eq!(display_width(&before), at);
        assert!(header[before.len()..].starts_with("STATUS"));
        let time_end = layout.x(&Column::Time) + layout.width(&Column::Time);
        let before_time_end: String = header.chars().take(time_end).collect();
        assert!(before_time_end.ends_with("TIME"));
    }

    #[test]
    fn a_collapsed_column_renders_a_letter_star_header_and_abbreviates_cells() {
        let mut overrides = ColumnOverrides::default();
        overrides.collapsed.insert(Column::Ram);
        let layout = ColumnLayout::new(120, Column::fixed_all(), &natural(16, 9), &overrides);

        assert!(layout.is_visible(&Column::Ram));
        assert_eq!(layout.width(&Column::Ram), 2);

        let header = layout.header_line();
        let at = layout.x(&Column::Ram);
        let before: String = header.chars().take(at).collect();
        assert_eq!(display_width(&before), at, "header must keep its column offsets");
        assert!(
            header[before.len()..].starts_with("R*"),
            "collapsed column must render a `R*` header: {header:?}"
        );

        assert_eq!(layout.cell(&Column::Ram, "512 MB"), "5");
    }

    #[test]
    fn a_width_override_clamps_to_the_spec_minimum() {
        let mut overrides = ColumnOverrides::default();
        overrides.widths.insert(Column::Module, 3);
        let layout = ColumnLayout::new(200, Column::fixed_all(), &natural(16, 9), &overrides);
        assert_eq!(layout.width(&Column::Module), min_width(Column::Module));

        let mut overrides = ColumnOverrides::default();
        overrides.widths.insert(Column::Module, 40);
        let layout = ColumnLayout::new(200, Column::fixed_all(), &natural(16, 9), &overrides);
        assert_eq!(layout.width(&Column::Module), 40);
    }

    #[test]
    fn reorder_changes_the_columns_iterator_order() {
        let mut order = Column::fixed_all();
        let git = order.iter().position(|c| c == &Column::Git).unwrap();
        order.swap(0, git);

        let layout = ColumnLayout::new(200, order, &natural(16, 9), &ColumnOverrides::default());
        let columns: Vec<Column> = layout.columns().map(|(c, _, _)| c).collect();
        assert_eq!(columns[0], Column::Git, "GIT must now lead the display order");
        assert_eq!(
            columns.last(),
            Some(&Column::Module),
            "the swapped column lands where MODULE was"
        );

        assert_eq!(layout.x(&Column::Git), ROW_INDENT);
    }
}
