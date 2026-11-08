//! Width-aware layout for the module-manager table.
//!
//! The table used to be drawn from fixed character widths and `format!`
//! padding, which pads but never truncates. A long module name, a
//! `waiting for prompt` status, a long rank tier, a large price or a wide
//! throughput pushed the columns after it to the right, and ratatui quietly
//! clipped the tail at the pane edge while the header stayed put.
//!
//! This module owns the ten columns instead: it measures with
//! [`unicode_width`] (cell width, not `chars().count()`), allocates widths from
//! the pane, expands every column into spare space, truncates each cell with a
//! trailing `…` and returns exactly-sized cells so no row can write past the
//! pane.

use std::collections::{HashMap, HashSet};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Horizontal alignment of a column's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// The columns of the module table, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Column {
    Module,
    Status,
    Time,
    Ram,
    Autostart,
    LiveOnly,
    Role,
    Rank,
    Cost,
    Semver,
    Git,
}

/// The number of columns the table knows about.
pub const COLUMN_COUNT: usize = 11;

/// The two cells every row reserves before its first column, matching the
/// list's long-standing indent.
pub const ROW_INDENT: usize = 2;

/// One separator cell between adjacent visible columns.
pub const COLUMN_GAP: usize = 1;

impl Column {
    /// Every column, in display order.
    pub const ALL: [Column; COLUMN_COUNT] = [
        Column::Module,
        Column::Status,
        Column::Time,
        Column::Ram,
        Column::Autostart,
        Column::LiveOnly,
        Column::Role,
        Column::Rank,
        Column::Cost,
        Column::Semver,
        Column::Git,
    ];

    /// This column's index into a natural-width array.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// This column's static spec.
    pub const fn spec(self) -> &'static ColumnSpec {
        &COLUMNS[self.index()]
    }

    /// This column's header label.
    pub const fn header(self) -> &'static str {
        self.spec().header
    }

    /// This column's value alignment.
    pub const fn align(self) -> Align {
        self.spec().align
    }
}

/// One column's fixed attributes.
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

/// The module table's column specs. `min_width` is a *content* floor; the
/// header width is folded in by [`min_width`], so a header can never clip.
pub const COLUMNS: [ColumnSpec; COLUMN_COUNT] = [
    ColumnSpec { header: "MODULE", min_width: 20, weight: 3, align: Align::Left },
    ColumnSpec { header: "STATUS", min_width: 9, weight: 2, align: Align::Left },
    ColumnSpec { header: "TIME", min_width: 6, weight: 2, align: Align::Right },
    ColumnSpec { header: "RAM", min_width: 4, weight: 1, align: Align::Right },
    ColumnSpec { header: "AUTOSTART", min_width: 9, weight: 1, align: Align::Left },
    ColumnSpec { header: "LIVE", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "ROLE", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "RANK", min_width: 4, weight: 1, align: Align::Left },
    ColumnSpec { header: "COST", min_width: 4, weight: 1, align: Align::Right },
    ColumnSpec { header: "SEMVER", min_width: 6, weight: 1, align: Align::Left },
    ColumnSpec { header: "GIT", min_width: 7, weight: 1, align: Align::Left },
];

/// Columns are dropped in this order when even their minimum widths cannot
/// fit. Version metadata (GIT, then SEMVER) goes first, then the narrower gated
/// columns; RAM is dropped after RANK. Module, status and time are the row's
/// identity and its latency, so they survive longest; at an absurdly narrow
/// pane the layout may become empty rather than overflow.
const DROP_ORDER: [Column; COLUMN_COUNT] = [
    Column::Git,
    Column::Semver,
    Column::Autostart,
    Column::LiveOnly,
    Column::Cost,
    Column::Rank,
    Column::Ram,
    Column::Role,
    Column::Status,
    Column::Time,
    Column::Module,
];

/// The display width of `text` in terminal cells.
pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// The minimum width of a column: its content floor or its header, whichever
/// is wider.
pub fn min_width(column: Column) -> usize {
    column.spec().min_width.max(display_width(column.header()))
}

/// The natural width of a column: the widest of its header, its minimum and
/// the supplied cell contents.
pub fn natural_width<I, S>(column: Column, cells: I) -> usize
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut width = min_width(column);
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

/// Operator overrides for one frame's table layout: which columns are
/// collapsed, any manual width overrides, and the display order. `Default` is
/// the natural table in [`Column::ALL`] order.
#[derive(Debug, Clone)]
pub struct ColumnOverrides {
    /// Columns collapsed to a `*` header with blank cells.
    pub collapsed: HashSet<Column>,
    /// Manual width overrides from shift+left/right (absent = natural width).
    pub widths: HashMap<Column, usize>,
    /// Column display order (reorderable via drag-and-drop).
    pub order: [Column; COLUMN_COUNT],
}

impl Default for ColumnOverrides {
    fn default() -> Self {
        Self {
            collapsed: HashSet::new(),
            widths: HashMap::new(),
            order: Column::ALL,
        }
    }
}

/// The allocated widths and offsets of the module table for one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnLayout {
    widths: [usize; COLUMN_COUNT],
    offsets: [usize; COLUMN_COUNT],
    visible: [bool; COLUMN_COUNT],
    used: usize,
    order: [Column; COLUMN_COUNT],
    collapsed: HashSet<Column>,
}

impl ColumnLayout {
    /// Build a layout for a pane of `avail` cells from per-column natural
    /// widths, honouring [`ColumnOverrides`] (collapse, width overrides and
    /// display order).
    ///
    /// If the natural widths fit, every visible column is expanded by weight
    /// until the table fills the pane. If they do not, columns shrink toward
    /// their minimums. Only when even those minimums cannot fit are columns
    /// dropped, in [`DROP_ORDER`].
    pub fn new(avail: usize, natural: [usize; COLUMN_COUNT], overrides: &ColumnOverrides) -> Self {
        let order = overrides.order;
        let mut visible = [true; COLUMN_COUNT];
        let mut widths = [0usize; COLUMN_COUNT];
        let mut floor = [0usize; COLUMN_COUNT];
        let mut pinned = [false; COLUMN_COUNT];

        for column in Column::ALL {
            let i = column.index();
            if overrides.collapsed.contains(&column) {
                // A collapsed column is two cells wide — the first letter of
                // its header plus `*` — never expands, and ignores its spec's
                // minimum.
                floor[i] = 2;
                widths[i] = 2;
                pinned[i] = true;
            } else if let Some(w) = overrides.widths.get(&column) {
                // A manual override is a fixed floor: shift+left clamps at the
                // spec minimum, shift+right grows past the natural width.
                floor[i] = (*w).max(min_width(column));
                widths[i] = floor[i];
                pinned[i] = true;
            } else {
                floor[i] = min_width(column);
                widths[i] = natural[i].max(floor[i]);
            }
        }

        loop {
            let visible_indices: Vec<usize> = (0..COLUMN_COUNT).filter(|&i| visible[i]).collect();
            if visible_indices.is_empty() {
                return Self::empty(order, overrides.collapsed.clone());
            }
            let overhead = ROW_INDENT + COLUMN_GAP * visible_indices.len().saturating_sub(1);
            let budget = avail.saturating_sub(overhead);
            let min_sum: usize = visible_indices.iter().map(|&i| floor[i]).sum();

            if min_sum > budget {
                // Still too wide even at minimums: drop the next column and
                // re-evaluate (the lost gap gives one cell back too).
                if let Some(column) = DROP_ORDER.iter().find(|c| visible[c.index()]) {
                    visible[column.index()] = false;
                    continue;
                }
                return Self::empty(order, overrides.collapsed.clone());
            }

            let natural_sum: usize = visible_indices.iter().map(|&i| widths[i]).sum();
            if natural_sum <= budget {
                expand(&mut widths, &visible_indices, &pinned, budget - natural_sum);
            } else {
                shrink(&mut widths, &visible_indices, &pinned, &floor, natural_sum - budget);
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

    fn empty(order: [Column; COLUMN_COUNT], collapsed: HashSet<Column>) -> Self {
        Self {
            widths: [0; COLUMN_COUNT],
            offsets: [0; COLUMN_COUNT],
            visible: [false; COLUMN_COUNT],
            used: 0,
            order,
            collapsed,
        }
    }

    /// Whether `column` survived the allocation.
    pub fn is_visible(&self, column: Column) -> bool {
        self.visible[column.index()]
    }

    /// The allocated width of `column` (0 when it was dropped).
    pub fn width(&self, column: Column) -> usize {
        self.widths[column.index()]
    }

    /// The cell offset of `column` from the start of the row (0 when dropped).
    pub fn x(&self, column: Column) -> usize {
        self.offsets[column.index()]
    }

    /// The total cells the table fills, including indent and gaps.
    pub fn used(&self) -> usize {
        self.used
    }

    /// Visible columns in display order, with their offsets and widths.
    pub fn columns(&self) -> impl Iterator<Item = (Column, usize, usize)> + '_ {
        self.order
            .iter()
            .copied()
            .filter(|c| self.is_visible(*c))
            .map(|c| (c, self.x(c), self.width(c)))
    }

    /// Fit one cell into its column. A collapsed column abbreviates the value
    /// to its first character instead of hiding it.
    pub fn cell(&self, column: Column, text: &str) -> String {
        if self.collapsed.contains(&column) {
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
                out.push_str(&self.cell(column, column.header()));
            }
        }
        out
    }

    /// The free cells between `left` and `right`, starting just after the
    /// separator that follows `left` and ending just before the separator
    /// that precedes `right`. Used for the engine's PAUSED/BLOCKED badge.
    pub fn span_between(&self, left: Column, right: Column) -> (usize, usize) {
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
        if self.is_visible(Column::Time) {
            (0, self.x(Column::Time).saturating_sub(COLUMN_GAP))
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
    widths: &mut [usize; COLUMN_COUNT],
    visible: &[usize],
    pinned: &[bool; COLUMN_COUNT],
    mut spare: usize,
) {
    let flexible: Vec<usize> = visible.iter().copied().filter(|&i| !pinned[i]).collect();
    if flexible.is_empty() {
        return;
    }
    if spare >= flexible.len() {
        for &i in &flexible {
            widths[i] += 1;
        }
        spare -= flexible.len();
    }
    if spare == 0 {
        return;
    }

    let total_weight: usize = flexible
        .iter()
        .map(|&i| Column::ALL[i].spec().weight)
        .sum::<usize>()
        .max(1);
    let mut remainders: Vec<(usize, usize)> = Vec::with_capacity(flexible.len());
    let mut handed_out = 0usize;
    for &i in &flexible {
        let weight = Column::ALL[i].spec().weight;
        let share = spare * weight / total_weight;
        widths[i] += share;
        handed_out += share;
        remainders.push((spare * weight % total_weight, i));
    }
    // Largest remainder first; the column index breaks ties deterministically.
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for &(_, i) in remainders.iter().take(spare - handed_out) {
        widths[i] += 1;
    }
}

/// Shrink `deficit` cells from visible, non-pinned columns, one cell at a time,
/// always taking from the column with the most weighted headroom. Deterministic
/// ties go to the earlier column.
fn shrink(
    widths: &mut [usize; COLUMN_COUNT],
    visible: &[usize],
    pinned: &[bool; COLUMN_COUNT],
    floor: &[usize; COLUMN_COUNT],
    mut deficit: usize,
) {
    while deficit > 0 {
        let mut best: Option<(usize, usize)> = None;
        for &i in visible {
            if pinned[i] {
                continue;
            }
            if widths[i] <= floor[i] {
                continue;
            }
            let score = (widths[i] - floor[i]) * Column::ALL[i].spec().weight;
            match best {
                Some((best_score, _)) if best_score >= score => {}
                _ => best = Some((score, i)),
            }
        }
        let Some((_, i)) = best else {
            break;
        };
        widths[i] -= 1;
        deficit -= 1;
    }
}

fn offsets_for(
    order: &[Column; COLUMN_COUNT],
    visible: &[bool; COLUMN_COUNT],
    widths: &[usize; COLUMN_COUNT],
) -> [usize; COLUMN_COUNT] {
    let mut offsets = [0usize; COLUMN_COUNT];
    let mut x = ROW_INDENT;
    let mut first = true;
    for column in order {
        let i = column.index();
        if !visible[i] {
            continue;
        }
        if !first {
            x += COLUMN_GAP;
        }
        first = false;
        offsets[i] = x;
        x += widths[i];
    }
    offsets
}

fn used_for(visible: &[bool; COLUMN_COUNT], widths: &[usize; COLUMN_COUNT]) -> usize {
    let count = visible.iter().filter(|&&v| v).count();
    if count == 0 {
        return 0;
    }
    ROW_INDENT
        + COLUMN_GAP * count.saturating_sub(1)
        + visible
            .iter()
            .enumerate()
            .filter(|(_, &v)| v)
            .map(|(i, _)| widths[i])
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn natural(module: usize, status: usize) -> [usize; COLUMN_COUNT] {
        let mut n = [0usize; COLUMN_COUNT];
        n[Column::Module.index()] = module;
        n[Column::Status.index()] = status;
        n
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
        // A three-cell window fits one wide char + the ellipsis, not two and a
        // half chars.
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
        assert_eq!(natural_width(Column::Autostart, ["A"]), 9);
        assert_eq!(natural_width(Column::LiveOnly, ["L"]), 4);
        assert_eq!(natural_width(Column::Status, ["waiting for prompt"]), 18);
    }

    #[test]
    fn a_wide_pane_expands_every_column_to_fill_it() {
        let n = natural(16, 9);
        let layout = ColumnLayout::new(120, n, &ColumnOverrides::default());
        assert_eq!(layout.used(), 120, "the table must fill the pane");
        for column in Column::ALL {
            assert!(layout.is_visible(column));
            assert!(
                layout.width(column) > natural_width(column, std::iter::empty::<&str>()),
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
            Column::ALL,
            [
                Column::Module,
                Column::Status,
                Column::Time,
                Column::Ram,
                Column::Autostart,
                Column::LiveOnly,
                Column::Role,
                Column::Rank,
                Column::Cost,
                Column::Semver,
                Column::Git,
            ]
        );
        assert_eq!(COLUMN_COUNT, 11);
        assert_eq!(Column::Ram.header(), "RAM");
        assert_eq!(Column::Ram.index(), Column::Time.index() + 1);
    }

    #[test]
    fn drop_order_spends_the_version_columns_before_the_row_identity() {
        let layout = ColumnLayout::new(40, natural(30, 20), &ColumnOverrides::default());
        assert!(!layout.is_visible(Column::Git), "GIT goes first");
        assert!(!layout.is_visible(Column::Git), "GIT goes second");
        assert!(!layout.is_visible(Column::Semver), "SEMVER goes third");
        assert!(layout.is_visible(Column::Module), "MODULE survives longest");
        assert!(layout.used() <= 40);
    }

    #[test]
    fn a_narrow_pane_shrinks_to_minimums_before_dropping() {
        let n = natural(30, 20);
        let layout = ColumnLayout::new(90, n, &ColumnOverrides::default());
        assert!(layout.used() <= 90);
        for column in Column::ALL {
            assert!(
                layout.is_visible(column),
                "{column:?} was dropped too early"
            );
            assert!(layout.width(column) >= min_width(column));
        }
        // Natural widths no longer fit, so at least one column is at its floor.
        assert!(Column::ALL.iter().any(|&c| layout.width(c) == min_width(c)));
    }

    #[test]
    fn an_impossibly_narrow_pane_drops_columns_in_priority_order() {
        let layout = ColumnLayout::new(24, natural(30, 20), &ColumnOverrides::default());
        assert!(!layout.is_visible(Column::Git), "GIT goes first");
        assert!(
            !layout.is_visible(Column::Autostart),
            "AUTOSTART goes second"
        );
        assert!(layout.is_visible(Column::Module), "MODULE survives longest");
        assert!(layout.used() <= 24);
    }

    #[test]
    fn tiny_widths_never_overflow_or_panic() {
        for avail in [0usize, 1, 2, 3, 5, 8, 12] {
            let layout = ColumnLayout::new(avail, natural(40, 30), &ColumnOverrides::default());
            assert!(
                layout.used() <= avail,
                "avail {avail} used {}",
                layout.used()
            );
            for column in Column::ALL {
                if layout.is_visible(column) {
                    assert!(layout.x(column) + layout.width(column) <= layout.used());
                }
            }
            let _ = layout.header_line();
            let _ = layout.span_between(Column::Status, Column::Time);
            let _ = layout.header_name_span();
        }
    }

    #[test]
    fn header_offsets_match_row_cells() {
        let layout = ColumnLayout::new(100, natural(30, 18), &ColumnOverrides::default());
        let header = layout.header_line();
        assert_eq!(display_width(&header), layout.used());
        // The header's STATUS label starts where a status cell starts.
        let at = layout.x(Column::Status);
        let before: String = header.chars().take(at).collect();
        assert_eq!(display_width(&before), at);
        assert!(header[before.len()..].starts_with("STATUS"));
        // A right-aligned TIME header ends at the TIME column's right edge.
        let time_end = layout.x(Column::Time) + layout.width(Column::Time);
        let before_time_end: String = header.chars().take(time_end).collect();
        assert!(before_time_end.ends_with("TIME"));
    }

    #[test]
    fn a_collapsed_column_renders_a_letter_star_header_and_abbreviates_cells() {
        let mut overrides = ColumnOverrides::default();
        overrides.collapsed.insert(Column::Ram);
        let layout = ColumnLayout::new(120, natural(16, 9), &overrides);

        // The collapsed column survives as a two-cell `R*` in the header.
        assert!(layout.is_visible(Column::Ram));
        assert_eq!(layout.width(Column::Ram), 2);

        let header = layout.header_line();
        let at = layout.x(Column::Ram);
        let before: String = header.chars().take(at).collect();
        assert_eq!(display_width(&before), at, "header must keep its column offsets");
        assert!(
            header[before.len()..].starts_with("R*"),
            "collapsed column must render a `R*` header: {header:?}"
        );

        // Its cells abbreviate to the first character, not truncate or hide.
        assert_eq!(layout.cell(Column::Ram, "512 MB"), "5");
    }

    #[test]
    fn a_width_override_clamps_to_the_spec_minimum() {
        // Shift+left cannot shrink below the column's header/minimum.
        let mut overrides = ColumnOverrides::default();
        overrides.widths.insert(Column::Module, 3); // below the 20 minimum
        let layout = ColumnLayout::new(200, natural(16, 9), &overrides);
        assert_eq!(layout.width(Column::Module), min_width(Column::Module));

        // Shift+right grows past the natural width.
        let mut overrides = ColumnOverrides::default();
        overrides.widths.insert(Column::Module, 40);
        let layout = ColumnLayout::new(200, natural(16, 9), &overrides);
        assert_eq!(layout.width(Column::Module), 40);
    }

    #[test]
    fn reorder_changes_the_columns_iterator_order() {
        // Move GIT to the front.
        let mut order = Column::ALL;
        order.swap(0, Column::Git.index());
        let overrides = ColumnOverrides { order, ..Default::default() };

        let layout = ColumnLayout::new(200, natural(16, 9), &overrides);
        let order: Vec<Column> = layout.columns().map(|(c, _, _)| c).collect();
        assert_eq!(order[0], Column::Git, "GIT must now lead the display order");
        assert_eq!(
            order.last(),
            Some(&Column::Module),
            "the swapped column lands where MODULE was"
        );

        // Offsets follow the new order: GIT starts at the row indent.
        assert_eq!(layout.x(Column::Git), ROW_INDENT);
    }
}
