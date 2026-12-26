---
name: nui-neon
description: Explain and configure nui-neon, a Unix terminal multiplexer driven by authoritative KDL state, atomic panes, flexible navigation layouts, pure edge containers, and layered KDL decoration. Use when editing its config, key bindings, gestures, themes, profiles, plugins, or state.
---

# nui-neon

nui-neon is a Unix terminal multiplexer derived from authoritative KDL state.
One background coordinator owns the catalog and hosts one serialized PTY owner
per pane in that single process. Clients send events, never stale replacement
states; disconnecting a client leaves all panes running.

## Core primitives

1. **Pane**: Atomic unit in state (`id`, optional `name`, `command`, `args`,
   `cwd`, `status`, runtime facts `pid`, `program`, `title`, saved Pi session
   `pi-session` / `pi-command`). Exists independently of visibility or layouts.
2. **Frame**: Optional saved binary split tree (`horizontal` / `vertical`,
   `share` in thousandths 1..=999, `leaf <pane_id>`).
3. **Navigation Layout**: Persisted reference-only map over panes and frames.
   Built-in kinds: `search`, `tree`, `fs`, `list`, `visits`, `notifications`,
   plus custom Lua plugin layouts. Classic `Session -> Workspace -> Window -> Pane`
   is simply the default `tree` layout variant.
4. **Visualization (`Ctrl+Alt+/`)**: Unified framed popup with top tabs for
   every Navigation Layout and live pane preview.
5. **Container**: Pure edge-anchored overlay placement (`top`, `bottom`,
   `left`, `right`) hosting `navigation`, a named Navigation Layout, or `empty`.
   No embedded terminal tab rows.
6. **Client**: Ephemeral connected viewer presence in state.
7. **Decoration**: Separate layered KDL configuration (`global -> profile -> state`).

## Inspect first

```nu
nui-neon --version
nui-neon help
nui-neon config path
nui-neon config show
nui-neon config check
nui-neon list
```

These commands never start a server. `nui-neon skill` prints this skill
verbatim without writing files.

Shells inside panes inherit `NUI_NEON_STATE`, `NUI_NEON_CONFIG`, and
`NUI_NEON_PANE`. Profiles (`--profile NAME`) are per client and not inherited.

## State file

Default: `$XDG_STATE_HOME/nui-neon/state.kdl` (fallback `~/.local/state/nui-neon/state.kdl`).
State-local decoration override: `<state>.decoration.kdl` (live).

```kdl
state version=1 {
    panes {
        pane 1 name="editor" command="/bin/zsh" cwd="/home/me/app"
    }
    frames {
        frame 1 {
            split vertical share=500 {
                leaf 1
                leaf 2
            }
        }
    }
    layouts active="search" {
        layout "search" kind=search
        layout "tree" kind=tree {
            group "main" role=session active=1 {
                group "dev" role=workspace active=1 {
                    group "code" role=window active=1 {
                        ref pane=1
                    }
                }
            }
        }
        layout "fs" kind=fs
        layout "list" kind=list sort=fs direction=asc mode=pane
        layout "visits" kind=visits view=recent
        layout "notices" kind=notifications
    }
    containers {
        container top edge=top height=50 shows=navigation
        container bottom edge=bottom height=35 shows="visits"
        container left edge=left width=35 shows="notices"
        container right edge=right width=35 shows="list"
    }
}
```

External edits to `state.kdl` are detected by content comparison before write
and applied live to all connected clients. Invalid edits are reported and
preserved untouched until fixed.

## Decoration layers: global -> profile -> state

1. Global: `$XDG_CONFIG_HOME/nui-neon/decoration.kdl` (`~/.config/...`).
2. Profile: `<config>/profiles/<name>.kdl` (`--profile <name>`).
3. State: `<state>.decoration.kdl` (live).

`editor` and `edit-config` are global-only. Accepted revisions are stored as
numbered files in `<file>.history/`. Delete newer revisions to roll back.
Manual global/profile edits take effect on `nui-neon reload` (or first import).
`Ctrl+Alt+,` opens the private fullscreen settings editor.

```nu
nui-neon config init
nui-neon config init --apply
nui-neon --profile work config init --apply
nui-neon config check
```

## Navigation, splits, containers, Vimcp, and Pi

- `Ctrl+Alt+/` toggles the tabbed Navigation Visualization (Search tab).
- `[` / `]` or `Alt+Left` / `Alt+Right` switch layout tabs (also while typing).
- `Ctrl+Alt+T/F/\/B` open Tree, Fs, List, or Visits directly.
- `Ctrl+Alt+Command+Space` or `t` inside a pane toggles the navigation container.
- `Ctrl+Alt+H/J/K/L` toggle left/bottom/top/right containers.
- `Ctrl+Alt+Backspace` switches to Normal mode; `Ctrl+Alt+I` returns to Insert;
  double-press (300 ms) or hold (600 ms) opens/raises navigation.
- `Ctrl+Alt+Space` toggles keyboard pass-through (reserved).
- `?` outside Insert mode opens filterable shortcut help.
- `Ctrl+Alt+P` then `s`/`v` splits, `h/j/k/l` focuses, `r`/`x` renames/deletes,
  `y` copies saved Pi session ID. `Ctrl+Alt+Enter` fullscreen, `Ctrl+Alt+M` detach.
- In navigation: `a` create pane, `r` rename, `u` unlink ref, `x` delete pane,
  `s` stop process, `m` + `Enter` merge split, `Space`/`d`/`y`/`Y`/`p`/`P`
  select/cut/copy-ref/clone/paste, `J`/`K` reorder, `o`/`O`/`f` sort/mode,
  `q` disconnect client, `Q` stop server.
- `Ctrl+Alt+V` / `Ctrl+Alt+Shift+V` / `Ctrl+Alt+Command+V` enter Vimcp copy mode.
- Drag inner edges to resize containers, split dividers to resize splits, and
  terminal text to copy via OSC 52.
- `pi` and `noopi` launchers in `<state>.bin` auto-load the bundled notification
  and session-tracking extension (`nui-neon pi-extension`).

## Safety

Lifecycle commands (`install`, `update`, `uninstall`/`remove`, `kill`) observe
by default and require `--apply` to execute. Confirm with the user before
running destructive operations, reloading live viewers, or modifying files.
