# Cockatiel TUI v2

A Blender-inspired Binary Space Partitioning (BSP) layout engine for the
Cockatiel chat engine. This is the **new** TUI, built as its own module.

## What makes it different from the v1 TUI

- **BSP layout tree** — the screen is a root rectangle recursively split into
  panes (H/V + ratio). Panes can be split, joined, resized, and re-arranged at
  runtime — not the fixed 5-pane grid of the v1 TUI.
- **Per-pane view dropdown** — every pane header shows `[v] <view_type>`.
  Click it (or press `Ctrl+T`) to swap that pane's content to any view:
  `cockatiel_info`, `logs`, `module_manager`, `engine_graph`, `prompts`, or
  `top_users`.
- **`top_users` is a first-class mountable pane** — no longer pop-out-only.
- **Persistence** — the layout tree (splits, ratios, view assignments) is
  saved to `layout.json` on quit / after every structural change, and restored
  on launch.
- **Accessibility** — spatial TTS announcements on focus moves (macOS `say`,
  Linux `spd-say`, Windows SAPI), an F1 help modal, and a guaranteed ESC
  safe-route.
- **Keymap config** — `hotkey_config.json` accepts the spec's
  `{global_context, window_management}` schema (legacy `{nav, modules, chart,
  editor}` still loads).

## Keybinds (defaults)

| Action | Key |
|---|---|
| Focus next / prev | `Tab` / `Shift+Tab` |
| Split pane vertically | `Ctrl+v` |
| Split pane horizontally | `Ctrl+h` |
| Join pane into sibling | `Ctrl+w` |
| Change pane view | `Ctrl+T` |
| Accessibility help | `F1` |
| Toggle TTS announcements | `Ctrl+u` |
| Quit | `q` (double-`Esc` also works) |

### Module manager (window defaults)

Every module action uses `Shift+<letter>` so lowercase letters stay free for
navigation.

| Action | Key |
|---|---|
| Start module | `Shift+Space` |
| Stop module | `Shift+X` |
| Delete module | `Shift+D` |
| Toggle autostart | `Shift+A` |
| Toggle live-only | `Shift+L` |
| Edit price / cost | `Shift+C` |
| Edit minimum rank | `Shift+R` |
| Edit authority | `Shift+G` |
| Edit credentials | `Shift+K` |
| Edit config | `Shift+E` |
| Pop out | `Shift+W` |
| Duplicate module | `Shift+Y` |
| Clear module config | `Shift+B` |
| Run tests | `Shift+V` |
| Open module browser | `Shift+N` |
| Manage profiles | `Shift+P` |
| Profiles dialog: select | `j`/`k` or `↑`/`↓` |
| Profiles dialog: activate (reserved → `auto`) / members | `Enter` (or `a`/Space) / `m` (or `→`) |
| Profiles dialog: create / style / rename / delete | `n` / `s` / `r` / `d` |
| Open database manager | `Shift+M` |
| Database manager: preview / execute / refresh stats cleanup | `p` / `e` then `y` / `r` |
| Open users | `Shift+O` |
| Select module | `Enter` |
| Restart engine | `Ctrl+r` |
| Remove engine (detach) | `Shift+Z` |
| Row navigation | `j`/`k` or `w`/`s` or `↑`/`↓` |
| Column select (any scroll) | `h`/`l` or `a`/`d` or `←`/`→` |
| Column resize | `Shift+Left` / `Shift+Right` |
| Collapse column | `Shift+H` |
| Toggle profile membership | `Enter`/`Space` on a profile column |

### Chart window (window defaults)

| Action | Key |
|---|---|
| Toggle message chart / metrics graph | `m` |
| Metrics: previous / next metric | `k` / `j` |
| Metrics: previous / next source | `h` / `l` |
| Metrics: previous / next window | `[` / `]` |
| Window presets / custom window | `1`–`4` / `5` |
| Pop out | `Shift+W` |

### Metrics viewer (`metrics` view)

A dedicated pane listing every reported metric (latest value, age, source and
sample counts) with a chart of the selected metric. It reuses the chart
window's metric selection, so switching metric here also moves the chart
window's metrics graph.

| Action | Key |
|---|---|
| Previous / next metric | `k`/`w` / `j` (or `↑` / `↓`) |
| First / last metric | `g` / `G` |
| Previous / next window | `←` / `→` |
| Window presets (5m / 1h / 6h / 24h) | `1`–`4` |
| Previous / next source | `h`/`a` / `l`/`d` |
| Cycle sort (name / latest / samples) | `s` |
| Refresh the charted series | `r` |
| Pop out | `Shift+W` |

## Layout persistence

The tree is stored as `layout.json` next to the TUI's `config.json`. It records
only the STRUCTURE (splits/ratios/leaf views), not window state — windows are
re-created fresh on load. Delete `layout.json` to reset to the default 5-pane
arrangement.

## Modules

This is a full TUI module: it supervises the engine + user database + all
modules, exactly like the v1 TUI (same supervisor/WS machinery), but renders
them through the BSP pane model instead of a fixed grid.

### Remote Nodes

`Shift+F` (the `F` binding in the modules window) opens the Remote Nodes panel.
It uses the same navigation/activation keys as the config editor (`j`/`k`/`w`/`s`
or arrows to move, `Enter` to edit/activate, `Esc` to cancel/close; `Tab` jumps
between the node list and the action rows on the panel). Actions are selectable
rows: Add Remote Node, Refresh, Approve Pending, Deny Pending, Set Listen Port,
and Close.

- **Add Remote Node** asks only Host/IP, Port, and optional Name, then its
  bottom `[Confirm]` row sends `node_connect`.
- On a successful connect the engine's discovered modules are shown as a
  checklist (`[ ] no` / `[x] yes`, toggled with `Space`). The bottom `[Confirm]`
  row sends `node_add_modules` with `{ node_id, system_name, modules, start: true }`;
  `Esc`/`[Cancel]` aborts. Modules then appear in the normal module manager as
  `<system_name>-<module_name>` via `module_list`.
- **Set Listen Port** uses the same form with a bottom `[Confirm]`/`[Cancel]`.
- Placements are shown from `node_list` (engine returns module aliases).

## Building

```sh
cargo build --release
```

Launch with `./target/release/cockatiel-tui-v2` (or `--no-engine` to skip
launching the engine). Run the test suite with `cargo test`.