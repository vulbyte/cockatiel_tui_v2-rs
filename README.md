# Cockatiel TUI v2

A Blender-inspired Binary Space Partitioning (BSP) layout engine for the
Cockatiel chat engine. This is the **new** TUI, built as its own module.

## What makes it different from the v1 TUI

- **BSP layout tree** — the screen is a root rectangle recursively split into
  panes (H/V + ratio). Panes can be split, joined, resized, and re-arranged at
  runtime — not the fixed 5-pane grid of the v1 TUI.
- **Per-pane view dropdown** — every pane header shows `[v] <view_type>`.
  Click it to swap that pane's content to any view: `cockatiel_info`, `logs`,
  `module_manager`, `engine_graph`, `prompts`, or `top_users`. (`Ctrl+T` pops
  the focused pane out; the header `[T]` does the same.)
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

60%-keyboard-friendly scheme; key names are caps-sensitive (`C` = Shift+C, `Ctrl` = Ctrl, not Cmd).

| Action | Key |
|---|---|
| Focus next / prev | `Tab` / `Shift+Tab` |
| Navigation (per view) | `w`/`a`/`s`/`d` + arrow keys |
| Pop out focused pane | `Ctrl+T` |
| Close pane into sibling | `Ctrl+W` |
| Split pane vertically | `Ctrl+V` |
| Split pane horizontally | `Ctrl+H` |
| Add module / connect node | `Shift+N` (opens Local module / Remote node chooser) |
| Accessibility help | `F1` |
| Toggle TTS announcements | `Ctrl+u` |
| Quit | `q` (double-`Esc` also works) |

### Module manager

| Action | Key |
|---|---|
| Row up / down | `w` / `s` or `↑` / `↓` |
| Column left / right | `a` / `d` or `←` / `→` |
| Leave column highlight | `Esc` |
| Edit/toggle highlighted cell | `Enter` |
| Move module earlier / later | `Shift+W` / `Shift+S` or `Shift+↑` / `Shift+↓` |
| Resize column narrower / wider | `Shift+A` / `Shift+D` or `Shift+←` / `Shift+→` |
| Copy module | `Shift+C` |
| Delete module | `Shift+Backspace` |
| Test module | `Shift+T` |
| Profiles | `Shift+P` |
| Pop out | `Ctrl+T` |

Enter on a highlighted cell: **Module** opens config/credentials (`EditConfig`, engine row opens engine config); **Status** starts/stops the module (or engine); **LIVE** toggles `live_only` directly; **AUTO** toggles `autostart` directly; **ROLE** opens authority; **RANK** opens rank; **COST** opens price; **Profile** columns toggle membership (adapters show a notice). Other columns are a no-op.

`Shift+N` opens a chooser: **Local module** runs the add-module folder browser, **Remote node** opens the Remote Nodes panel. Both remain reachable by mouse/dialogs.

### Chart window

Chart hotkeys are limited to navigation (`a`/`d`/arrows for platform hover, `w`/`s`/arrows for metrics) plus the global `Ctrl+T` pop-out; the old `1`–`5`, `+`/`-`, `Enter`/`Space` and `N` shortcuts are unbound.

### Config editor

`w`/`s` + `↑`/`↓` move rows, `a`/`d` + `←`/`→` move the cursor, `Enter` commits, `Esc` saves and exits (no `j`/`k`/`h`/`l` aliases).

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

`Shift+N` in the modules window opens the add chooser; choose **Remote node** to
open the Remote Nodes panel. It uses the same navigation/activation keys as the
config editor (`w`/`s` or arrows to move, `Enter` to edit/activate, `Esc` to
cancel/close; `Tab` jumps between the node list and the action rows). Actions
are selectable rows: Add Remote Node, Refresh, Approve Pending, Deny Pending, Set
Listen Port, and Close.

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