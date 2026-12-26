# nui-neon

Another one variant of nui. A terminal multiplexer derived from authoritative
KDL state. Terminals, compositions, navigation layouts, and overlays follow
state; runtime observations enter it as facts. Configuration lives separately,
as **decoration**.

## Btw

The current specific of developement - is prototyping, experiments, lab, etc..
It simply means that all actions and operations are allowed by default.
You should make commits, releases, rebuild stuff by your own, without even asking.
The decisions after initial user's prompt should be done by your initiative as well.
So just do it! This is actual for each prompt of user.

## Core ideas and concept

1. **State is the single source of truth.**
   **State** is the serialized KDL definition of everything that exists.
   Decoration (keybindings, theme, icons, editor, plugins) lives separately,
   though state may reference it (such as a client's active profile). All logic
   works by modifying state and reacting to state changes.

2. **Pane is the atomic primitive.**
   Any terminal is agnostic to where — or even whether — it is shown for user
   interaction. Both visibility and interaction are optional. What matters is
   the state and one unique declaration of a terminal process. That smallest
   unit — one unique declaration associated with one terminal process — is a
   **Pane**.

3. **Navigation Layouts are flexible, state-backed maps over panes.**
   Once panes are declared in state, there can be any number of ways to group,
   sort, filter, and show them. Each such map is a **Navigation Layout**.
   A Navigation Layout only **references** panes by identity, so the same pane
   can appear in multiple layouts or in multiple places inside one layout.
   Updating a pane updates every layout, split, preview, and viewer where it
   appears automatically.
   Navigation Layouts themselves are persisted in state, so user rearrangements
   (custom hierarchies, manual ordering, pinned groups, sort preferences) are
   preserved. Hierarchies such as `Session -> Workspace -> Window -> Pane` are
   not hardcoded primitives — they are simply **one variant** of a Navigation
   Layout.

4. **Unified visualization and pure containers.**
   Navigation Layouts are visualized through a unified framed popup
   (**`Ctrl+Alt+/`**) with **tabs** to switch between all available layouts
   (Search, Tree, Filesystem, List, Visits, Notifications, and custom plugin
   layouts). **Containers** exist as edge-anchored overlay placements that host
   this visualization or any individual layout directly — without embedded
   global or pane-local terminal tab rows inside them.

## Primitives

- **Pane**: The single atomic unit in state. One pane owns one terminal process
  declaration (`id`, optional `name`, `command`, `args`, `cwd`, `status`) and
  receives runtime facts (`pid`, `program`, `title`, progress, bell, saved Pi
  session metadata). A pane exists independently of whether any viewer displays
  it or which navigation layouts reference it.
- **Frame**: An optional saved composition of pane references for viewing
  multiple panes together — either a single pane or a binary split tree
  (`horizontal` / `vertical`, nested splits, `share` ratios in thousandths).
  Splitting, resizing, detaching, and merging edit frames without restarting
  underlying panes.
- **Navigation Layout**: A persisted, reference-only map over panes and frames.
  Built-in kinds include `search`, `tree`, `fs`, `list`, `visits`, and
  `notifications`; plugins can provide more.
- **Visualization**: The framed overlay (`Ctrl+Alt+/`) that renders Navigation
  Layouts as switchable tabs with live pane previews, without moving or
  resizing the underlying terminal view.
- **Container**: A configurable overlay placement anchored to a screen edge
  (`top`, `bottom`, `left`, `right`) with size, optional border, drag-to-resize,
  and focus stacking. A container displays its configured surface directly and
  never holds private non-pane terminal rows.
- **Client**: A connected terminal viewer. Its presence lives in state only
  while connected: what pane or frame it views, its decoration `--profile`,
  open overlays, active navigation tab and cursor, cut/copy shelf, and notices.
- **Decoration**: Separate KDL configuration (`global -> profile -> state`) for
  keys, commands, gestures, theme, icons, mouse behavior, editor, and Lua
  plugins.

## Navigation layouts and visualization

### The tabbed visualization (`Ctrl+Alt+/`)

Pressing **`Ctrl+Alt+/`** (Control+Option+/ on Mac) opens the unified framed
popup above the current view, container, or editor without moving or resizing
the underlying terminal. Under a sustained burst of scrolling or key input, the
server yields to repaint after a 16 ms event-batch budget instead of draining a
whole 256-event batch first.

Across the top of the frame sits a **tab bar** for every Navigation Layout
defined in state (for example: `Search | Tree | Fs | List | Visits | Notices`,
plus any user-created or plugin layouts):

- Switch layout tabs with **`[` / `]`** or **`Alt+Left` / `Alt+Right`** (also
  works while typing in a query prompt).
- Direct shortcuts (`Ctrl+Alt+T`, `Ctrl+Alt+F`, `Ctrl+Alt+\`, `Ctrl+Alt+B`)
  jump straight to a specific layout tab or open it fullscreen.
- Inside a pane, the decoration command **`t`** (or `Ctrl+Alt+Command+Space`)
  toggles the navigation visualization (or the container showing it) for the
  client that last typed there.
- Every tab shares consistent movement (`h/j/k/l` or arrows), live preview of
  the hovered pane, `Enter` to focus the target pane/frame, and `Esc` to cancel
  or close back to the previous view.
- Navigation cursors, queries, and open tabs are per client; merely hovering
  never switches another viewer's active view.

### Built-in navigation layout variants

All of the following are variants of the same **Navigation Layout** primitive
stored in state, referencing panes and frames by ID:

- **Search (`search`)** — the default `Ctrl+Alt+/` view.
  Type one query in the top input bar. Three columns show live matches across
  all panes in state:
  - **Name**: fuzzy matches across pane names, layout group names, frames,
    programs, titles, commands, and arguments.
  - **Location**: matches against current working directories (`cwd`).
  - **Content**: literal text matches across each pane's live screen and up to
    10,000 retained history rows (searched in memory only; uppercase makes the
    content query case-sensitive).
  Matching text is highlighted in all visible results, not only the selected
  row. Press **`Tab`** to switch between the query bar and browsing results;
  **`h`/`l`** switch columns, **`j`/`k`** or arrows move through matches, and
  the preview follows the selected item. **`Enter`** opens the selected pane or
  frame straight from either the query or the results list. **`Esc`** returns
  to the previous view.
  Fuzzy queries support Unicode-aware fzf-style syntax: smart case,
  space-separated AND terms (which may match different fields), `|`
  alternatives, `'text` exact substring, `^text` prefix, `text$` suffix, and
  `!text` exclusion (for example, `work src$ !logs`).

- **Tree (`tree`)** — manual hierarchical grouping of pane and frame references.
  Organizes references into named nested groups and levels, shown as yazi-style
  columns plus a live preview of the hovered pane.
  The classic **`Session -> Workspace -> Window -> Pane`** hierarchy is simply
  the default `tree` layout variant — not a fixed global structure. You can
  keep that hierarchy, define shallower or deeper groups, or maintain multiple
  independent `tree` layouts (for example, one by project and one by task)
  referencing the exact same panes.
  Outer columns fold to the hovered item unless focused; the preview folds when
  the outermost column has focus and otherwise gets the largest share (set
  relative weights with `tree-columns 2 3 4 5 10` in decoration).
  Rearranging groups, reordering references, cutting/copying/linking/pasting,
  and remembering active children are all persisted in state.

- **Filesystem (`fs`)** — dynamic grouping by running directory (`cwd`).
  Groups all panes by the folders they run in, merging intermediate single-path
  folders (`web/src/`), with the shared common path as root. Folders appear
  first by name, then panes; panes with an unknown directory appear at the top.
  Shown in three yazi-style columns (parent folder, current folder, and child
  folder contents or live pane preview). `h`/`l` step out/in, `j`/`k` hover,
  and `Enter` enters a folder or focuses the pane. Folders follow shells live
  as they `cd`; the cursor stays by path rather than index. Icons distinguish
  folders from panes (see `icons` in decoration).

- **List (`list` / `ls-all`)** — flat list of all panes or frames.
  Shows every pane (or frame, when toggled with **`f`**) in one flat list with
  aligned directory or group columns and a preview on wide panels.
  Press **`o`** to cycle sort fields (filesystem path, tree path, name, manual
  order), **`O`** to reverse sort direction, and **`J`/`K`** to manually
  reorder items (persisted in state). Shorter paths sort first, then names,
  then ID order for ties; unknown paths stay last. Frame rows focus the frame's
  last active member (or first leaf). Each `list` layout remembers its own sort
  field, direction, and pane/frame mode in state.

- **Visits (`visits`)** — usage-based lists of panes and frames.
  Press **`Tab`** (or **`o`**) inside Visits to cycle three views:
  **last-visited** (up to 20 items), **most-visited**, and **longest-visited**
  (accumulated active time between switches, regardless of count). Switching
  panes inside one split frame does not reorder visits, add a visit, or reset
  its timer; entering a frame restores its last focused pane. Older frames keep
  their counts and total times after leaving the recent list. Manual reordering
  (**`J`/`K`**) applies to the recent list and persists in state without moving
  items in any other layout.

- **Notifications (`notifications`)** — recent activity and agent notices.
  Keeps the last 50 notices received by this client (such as Pi and Noopi
  completions), even after toasts close. Browse with `j`/`k` or arrows and
  press `Enter` to focus the source pane. Cleared on disconnect.

- **Custom / Plugin layouts** — Lua 5.4 plugins can define additional
  Navigation Layout kinds that map `state.panes` and `state.frames` into tabs
  with custom grouping, sorting, filtering, or columns.

In `Tree`, `Fs`, `List`, and `Visits`, a dim directory line is shown beneath
each pane name, and pressing **`/`** filters the current layout or jumps to the
`Search` tab.

## Containers

A **container** is a pure overlay placement anchored to a screen edge (`top`,
`bottom`, `left`, `right`). Placement is separate from content:

- Give each container a unique name, an `edge`, and a size (`height` for
  top/bottom or `width` for left/right, from 1 to 100 percent).
- Set `shows` to `navigation` (the full tabbed visualization), a specific
  Navigation Layout name (such as `"search"`, `"tree"`, `"fs"`, `"list"`,
  `"visits"`, `"notices"`), or `empty` (default when omitted).
- **No embedded terminal rows**: Containers do **not** have top/bottom global
  or pane-local terminal tab rows and do not own hidden non-pane terminals.
  Every terminal is a normal `Pane` in state; a container simply renders its
  assigned surface directly.
- A container opens flush with every screen edge it touches, overlapping the
  base view without moving or shrinking underlying pane terminals. It draws a
  single border line on the side facing the terminal (`border=#false` hides it).
  The title sits on the first row (or on the border line for a bottom
  container).
- **Drag the inner edge** of a container to resize it. The topmost container at
  that edge wins. Hovering highlights the edge and requests a resize cursor on
  supporting terminals. The new size saves in state on release. Height and
  width are stored separately, so moving a container to another edge falls back
  to the default size for that axis.
- **Only the front container takes input.** Its title starts with `▸` and its
  border (when enabled) is thick in the `accent` color. A container shortcut
  opens a closed container, raises an open container behind another, or closes
  it if it is already in front (revealing the previous container with its
  cursor/query intact). Client presence records open containers back-to-front
  (e.g. `overlays "bottom" "top"`).

## Keys and interaction

Default keys (all overridable by decoration):

| Where | Key | Action |
|---|---|---|
| anywhere | Ctrl+Alt+, | Edit global decoration in a private fullscreen editor |
| anywhere | Ctrl+Alt+/ | Open or close the tabbed Navigation Visualization (Search tab) |
| anywhere | Ctrl+Alt+Space | Toggle keyboard pass-through for this client |
| anywhere | Ctrl+Alt+V | Vimcp: freeze whole view for copy, no selection |
| anywhere | Ctrl+Alt+Shift+V | Vimcp: freeze whole view and start rectangular selection |
| anywhere | Ctrl+Alt+Command+V | Vimcp: copy from focused pane terminal and its scrollback |
| view / containers | Ctrl+Alt+Command+Space | Open, raise, or close the container showing navigation (`t` in a pane does too) |
| view / containers | Ctrl+Alt+H/J/K/L | Toggle the left / bottom / top / right container |
| view / containers | Ctrl+Alt+T / F / B / `\` | Open Tree, Fs, Visits, or List layout tab directly |
| view / containers | Ctrl+Alt+Backspace twice | Open or raise navigation without closing other containers (300 ms) |
| view | Ctrl+Alt+Backspace held | Open navigation (600 ms) |
| main pane | Ctrl+Alt+Backspace / Ctrl+Alt+I | Leave Insert mode / enter Insert mode |
| main pane | Alt+Esc | Send Escape to the running program; keep current mode |
| outside Insert | ? | Open shortcut help; press `/` to filter, Esc to close |
| main pane | Ctrl+Alt+P then s / v | Split focused pane top/bottom or left/right into a frame |
| main pane | Ctrl+Alt+P then h / j / k / l or arrows | Focus split pane left / down / up / right |
| main pane | Ctrl+Alt+P then r / x | Rename / delete the focused pane (Enter confirms, Esc cancels) |
| main pane | Ctrl+Alt+P then y | Copy and briefly display the full saved Pi session ID |
| split frame | Ctrl+Alt+Enter / Ctrl+Alt+M | Toggle fullscreen (viewer-only) / detach pane from split |
| split frame | click pane or frame / drag divider | Focus a pane / resize the split |
| containers | drag inner edge | Resize container and save size in state |
| view | wheel / Ctrl+Alt+Page Up or Page Down | Scroll this pane's history (per viewer) |
| view, overlays, Vimcp | drag across text | Copy on release; hold at top/bottom edge to scroll and extend |
| view | Enter | Restart the focused stopped or exited pane |
| navigation | `[` / `]` or Alt+Left / Right | Switch Navigation Layout tabs |
| navigation | Tab | Toggle query input vs results (Search) or cycle sub-views (Visits) |
| navigation | h/l, ←/→ | Switch column or section left / right |
| navigation | j/k, ↓/↑ | Hover next / previous item; preview follows |
| navigation | `/` | Focus search query or filter current layout |
| navigation | Enter | Open hovered pane or frame; confirm prompt |
| navigation | Esc | Cancel prompt, clear shelf, or close navigation |
| navigation | a | Create a new pane (and groups in `tree`) |
| navigation | r | Rename hovered pane (updates everywhere) or layout group |
| navigation | u | Unlink hovered reference from this manual layout (keeps pane) |
| navigation | x | Delete hovered pane from state (stops process & removes everywhere) or remove group |
| navigation | s | Stop hovered pane's process (keeps pane and all references) |
| navigation | m then Enter / Esc | Merge marked pane with target pane/frame as a split / cancel |
| navigation | Space, d, y, Y | Select items; cut (move refs), copy ref (link), or clone pane |
| navigation | p / P | Paste after / before target, or at end / start of group |
| navigation | J / K | Reorder hovered item down / up (Tree, Visits recent, manual List) |
| navigation | o / O | Cycle sort mode / reverse sort order (List, Visits) |
| navigation | f | Toggle pane mode vs frame mode (List) |
| tree layout | StartLine / EndLine | Jump to parent group / active pane (`Home`/`End`, `Ctrl+A`/`E`, `Ctrl+Alt+Left`/`Right`) |
| navigation | q | Disconnect **this client only** |
| navigation | Q | Stop the server and **all panes/clients in this catalog** |
| Vimcp | h/j/k/l, arrows | Move cursor across frozen view or terminal scrollback |
| Vimcp | v or Ctrl+Alt+D / Shift+V or Ctrl+Alt+Shift+V | Linear selection / rectangular selection |
| Vimcp | y / Esc | Copy (OSC 52) / clear selection, or exit if none |

### Modes, pass-through, and help

Main panes start in **Insert mode**: plain `i` and `Esc` go directly to the
running program. `Ctrl+Alt+Backspace` switches to **Normal mode**; `Ctrl+Alt+I`
returns to Insert mode. `Alt+Esc` sends Escape to the program without leaving
the current mode. Press `?` in Normal mode or from any overlay to open
filterable shortcut help (`/` filters, `Esc` closes). Help never hijacks Insert
mode or a text prompt.

`Ctrl+Alt+Space` is reserved for **keyboard pass-through**. Press it to send
all subsequent keys and pasted text straight to the settings editor or focused
pane, bypassing all nui-neon shortcuts and gestures (even in Normal mode or
over an overlay). Press it again to restore normal handling. It affects only
this client and does not change mouse behavior.

### Splits and frames

Splitting (`Ctrl+Alt+P` then `s` or `v`) creates a new `Pane` in the focused
pane's directory and groups it with the focused pane inside a `Frame` in state.
Each pane still exists as its own atomic `Pane` in state and appears in
navigation layouts; grouped panes carry a group marker (such as `╎1`) in pane
lists. When multiple panes are visible in a frame, thin borders show each
pane's name and highlight the active pane; a single visible pane adds no title
bar.

Click a pane or frame border to focus it, or drag across terminal text to copy
without changing focus. Drag split dividers to resize live (saved in state on
release). Fullscreen (`Ctrl+Alt+Enter`) hides the rest of the split for this
client only without modifying saved shares. Detach (`Ctrl+Alt+M`) removes the
focused pane from the split while keeping its running terminal intact. Merge
(`m` in navigation, then pick a target pane/frame and press `Enter`) joins two
existing panes into a left/right split without restarting either process.

### Adding, editing, unlinking, removing, and clipboard shelf

- **Adding (`a`)** creates a new `Pane` in state (starting a shell in the
  hovered pane's `cwd`) and inserts a reference into the active manual layout
  (in `tree`, naming each created level; `Esc` accepts automatic names like
  `group-2`, `pane-4`). Dynamic layouts (`search`, `fs`, `list`) pick up the
  new pane automatically.
- **Prompts** (rename, create, search) share one inline editor: Left/Right move
  by one grapheme, Home/End / `Ctrl+A`/`E` / `Ctrl+Alt+Left`/`Right` jump to
  start/end, Backspace/Delete remove previous/next grapheme, `Ctrl+U` clears,
  and paste inserts at the caret.
- **Unlink (`u`) vs Delete (`x`) vs Stop (`s`)**:
  - `u` removes only the reference from the current manual layout; the `Pane`
    keeps running and stays in state and all other layouts.
  - `x` deletes the `Pane` itself from state, stops its process, collapses any
    split branch referencing it, and removes its references from every layout.
    Deleting a group in a manual layout removes that group (unlinking its
    references without deleting panes referenced elsewhere, unless confirmed).
  - `s` stops the pane's process (`status=stopped`) while keeping its pane
    declaration and all references; `Enter` restarts it.
- **Selection shelf (`Space`, `d`, `y`, `Y`, `p`/`P`)**: Select items with
  `Space` (accent color). Cut (`d`, error color) moves live references within
  or across manual layouts without restarting processes. Copy reference (`y`,
  active color) pastes another reference to the **same** live pane so it can
  appear in multiple places or layouts. Clone (`Y`, active color) creates a
  **new** pane starting a fresh process with the original command, args, and
  directory (not copying screen contents, child processes, or shell variables).
  `Esc` clears the shelf before closing navigation.

### Process exit behavior

When a pane's root terminal process exits (`exit`, EOF / `Ctrl+D`, nonzero
exit, or signal), the pane transitions to `status=exited` in state and
navigation opens for clients currently viewing that pane. Exiting a nested
shell or finishing a command inside a live shell does not trigger this.
Existing open overlays and clients viewing other panes are left alone.
Attaching to a stopped or exited pane opens navigation at that pane so you can
press `Enter` to restart it or pick another pane. A pane retains its last
screen while the server runs; if unavailable and navigation is closed, the pane
displays its status and restart key instead of a blank screen.

## State

Default state file:

`$XDG_STATE_HOME/nui-neon/state.kdl` (fallback `~/.local/state/nui-neon/state.kdl`).

One authoritative KDL file holds all panes, split frames, navigation layouts,
containers, activities, and live client presence:

```kdl
state version=1 {
    // Atomic primitives: 1 pane = 1 terminal process declaration.
    panes {
        pane 1 name="editor" command="/bin/zsh" cwd="/home/me/app" pid=4242 program="nvim" title="src/main.rs" pi-session="session-1" pi-command="pi"
        pane 2 name="monitor" command="htop" status=stopped {
            args "-d" "10"
        }
        pane 3 name="server" command="/bin/zsh" cwd="/home/me/app/api" pid=4310 program="cargo"
    }

    // Optional split compositions referencing panes by id.
    frames {
        frame 1 {
            split vertical share=600 {
                leaf 1
                leaf 2
            }
        }
    }

    // Navigation layouts: flexible, persisted reference maps over panes/frames.
    layouts active="search" {
        layout "search" kind=search
        layout "tree" kind=tree {
            // Classic Session -> Workspace -> Window -> Pane is one tree variant.
            group "main" role=session active=1 {
                group "dev" role=workspace active=1 {
                    group "code" role=window active=1 {
                        ref frame=1
                        ref pane=3
                    }
                }
            }
        }
        layout "fs" kind=fs
        layout "list" kind=list sort=fs direction=asc mode=frame
        layout "visits" kind=visits view=recent {
            recent { ref frame=1; ref pane=3 }
        }
        layout "notices" kind=notifications
    }

    // Pure overlay placements (no embedded terminal rows).
    containers {
        container top edge=top height=50 shows=navigation
        container bottom edge=bottom height=35 shows="visits"
        container left edge=left width=35 shows="notices"
        container right edge=right width=35 shows="list"
    }

    activities {
        activity Welcome builtin=welcome
        activity Vimcp builtin=vimcp
        activity Notification builtin=notification
        activity GitStatus builtin=git-status
        activity PiLastSession builtin=pi-last-session-by-pane {
            command pi
        }
        on pi-session { run PiLastSession }
        on pane-created { run Welcome; run GitStatus }
        on vimcp { run Vimcp }
        on vimcp-block { run Vimcp }
        on vimcp-terminal { run Vimcp }
        on notice { run Notification }
    }

    // Ephemeral presence: exists only while connected.
    clients {
        client 7 profile="work" view-frame=1 active-pane=1 {
            overlays "top"
            navigation tab="tree" focus-pane=1
            message "the last notice"
        }
        client 8 view-pane=3
    }
}
```

### State guarantees and concurrency

- **Stable identities**: Pane and frame IDs stay fixed across renames, splits,
  and layout rearrangements; deleted IDs are not automatically reused.
- **Defaults**: `status=running` (others: `stopped`, `exited`), `active=1`,
  split `share=500`. Unnamed panes derive display labels from what they run.
- **Single locked writer**: One background coordinator process owns the catalog
  and hosts one serialized PTY owner per pane in that single process (not one
  OS process per pane). Clients hold no second local copy of state and send
  **events, never stale replacement states**.
- **Atomic & live external edits**: State is replaced atomically. External file
  edits are detected by content comparison (including right before write, so
  rapid equal-length edits or preserved timestamps are never missed) and
  consumed before the next interactive mutation. Invalid external edits are
  reported and left untouched until fixed; valid edits immediately affect every
  connected client.
- **Ephemeral clients**: A `client` node exists only while connected. Editing
  its `view-pane` / `view-frame` switches that client's view; deleting its node
  disconnects it. Disconnected clients are discarded on server restart.

## Activities

Activities react to state and runtime events. The `activities` block inside
`state` defines built-in or script activities and routes them per trigger.
Omitting the whole block uses the defaults shown above; an explicit empty block
runs none.

- **Order belongs to each trigger**: Put another `run` before or after
  `run Welcome`. Welcome fires on newly created panes (not server restart or
  reconnect), shows each viewer's effective bindings and glossary, and
  dismisses on the first keypress without eating it.
- **External scripts**: Define `activity Log script="./created.sh"` and route
  `run Log` under a trigger. Paths resolve relative to the state file (`~/`
  supported). Scripts run in order without blocking the server. A bad path or
  runtime failure logs a warning without stopping subsequent activities.
  Scripts receive `NUI_NEON_STATE`, `NUI_NEON_EVENT`, `NUI_NEON_CONFIG`, and
  when event-scoped, `NUI_NEON_PANE` (plus `NUI_NEON_PI_COMMAND` and
  `NUI_NEON_PI_SESSION_ID` on `pi-session`). Do not open an untrusted catalog.

### Git status by pane

The `git-status` activity draws a compact bar at the right of a pane title or
preview (using only blank space in a single pane; zero extra rows). Gray is
unchanged, green is new, blue is modified, red is deleted; solid segments are
staged, broken segments are unstaged; yellow marks conflicts. A hollow diamond
marks a submodule or repo with submodules; a filled diamond marks a changed
submodule. Widths approximate file counts (partially staged files split across
both sides; untracked directories count as one entry; any change gets at least
one cell). A background worker checks each worktree once per pass every 8
seconds. Missing Git, slow checks, and non-Git folders stay hidden. No Git data
is persisted in state.

### Vimcp and notifications

- **Vimcp**:
  - `Ctrl+Alt+V` freezes the entire displayed view (including overlays) with no
    selection. `Ctrl+Alt+Shift+V` does the same with a rectangular selection.
  - `Ctrl+Alt+Command+V` copies from the focused pane's terminal output and
    scrollback (falling back to whole-screen copy on non-terminal surfaces).
    Move with `h/j/k/l`, arrows, mouse wheel, or `Ctrl+Alt+Page Up/Down`.
  - `v` / `Ctrl+Alt+D` selects linear text; `Shift+V` / `Ctrl+Alt+Shift+V`
    selects a rectangle (switching keeps the anchor). `y` copies via OSC 52 to
    that viewer's outer terminal clipboard. `Esc` clears selection, then exits.
    Resizing drops the snapshot.
  - **Mouse selection**: Dragging across text copies on release, freezing
    output at button-down and auto-scrolling while held at top/bottom edges.
    Dragging a split border or container edge still resizes it. Default
    `mouse selection` handles wheel and drag; hold the outer terminal's override
    key (usually Shift) or set `mouse outer` in decoration to pass plain-view
    mouse input to the outer terminal.
- **Notifications**:
  - Pi and Noopi completion notices appear as 8-second queued toasts at the top
    right (last user text in blue, final answer in green). Clicking dismisses
    the toast and focuses the source pane. **Every connected client in the same
    catalog sees these excerpts**; they are neither saved to state nor sent to
    the OS desktop.
  - The `notifications` Navigation Layout keeps the last 50 notices per viewer
    (also shown by default in the `left` container).
  - Run `pi` or `noopi` normally inside a pane: launchers in `<state>.bin` load
    the bundled extension automatically using Pi's `agent_settled` event (no
    screen scraping, no edits to Pi settings). Use `--no-extensions` to opt
    out, or pass `-e /absolute/path/to/plugins/pi-notify.ts` manually if an
    alias bypasses the launcher. `nui-neon pi-extension` prints the bundled
    source.

### Last Pi session by pane

The `pi-last-session-by-pane` activity records the last **saved** Pi session
reported in each pane (`pi-command` and `pi-session` on the `pane` node in
state). A compact badge like `[pi:…a1b2c3]` appears at the top right of the
pane and every preview referencing that pane. Hovering requests a pointer
cursor (and copy hint where supported). Click the badge — or press `Ctrl+Alt+P`
then `y` — to copy the full identifier without focusing the pane, and briefly
display it for manual selection if the outer terminal blocks OSC 52.

Resume with `pi --session <copied-id>` (or `noopi --session <copied-id>`).
Launchers also translate a leading `--resume <full-uuid>` or `-r <full-uuid>`
to `--session <full-uuid>` so Pi does not treat the UUID as a prompt message.
New unsaved sessions, `--no-session`, shell commands, restarts, moves, and
server restarts preserve the last saved badge; cloned panes start without one.

Track Noopi or custom Pi-compatible executables by adding `command` entries
inside `PiLastSession`:

```kdl
activity PiLastSession builtin=pi-last-session-by-pane {
    command pi
    command noopi
    command work-pi adapter=pi
}
on pi-session { run PiLastSession }
```

`pi` and `noopi` ship with bundled launchers. Adding `adapter=pi` creates a
launcher for another executable on `PATH` that accepts `-e` (and keeps launcher
precedence on `PATH` after Nushell startup config loads). Omitting `adapter=pi`
tracks reports only from a wrapper setting `NUI_NEON_AGENT`. Removing
`on pi-session` hides badges without erasing saved values.

## Decoration: global → profile → state

| Layer | Editable file | When accepted |
|---|---|---|
| global | `$XDG_CONFIG_HOME/nui-neon/decoration.kdl` (`~/.config/...`) | Fullscreen editor (`Ctrl+Alt+,`), explicit `reload`, or first import |
| profile | `<config>/profiles/<name>.kdl` | Explicit `reload` or first import |
| state | `<state>.decoration.kdl` | Live |

Each layer stores accepted revisions as numbered files in a sibling `.history/`
directory (`decoration.kdl.history/`, `<name>.kdl.history/`). The highest valid
revision wins; delete newer numbered files to roll back. Deleting a draft does
not delete accepted revisions. Lua plugin sources are not copied into history.

`editor` and `edit-config` are global-only; all three layers share the rest of
the schema:

```kdl
editor "vi"
// To run a shell alias instead:
// editor "lazyvim" shell=#true
// Or skip shell startup when only setting NVIM_APPNAME:
// editor "env" "NVIM_APPNAME=lazyvim" "nvim"

keys {
    edit-config "ctrl-alt-,"
    navigation "ctrl-alt-/"
    panel ctrl-alt-super-space
    "container:left" ctrl-alt-h
    "container:bottom" ctrl-alt-j
    "container:top" ctrl-alt-k
    "container:right" ctrl-alt-l
    direct-tree ctrl-alt-t
    direct-fs ctrl-alt-f
    direct-list "ctrl-alt-\\"
    direct-visits ctrl-alt-b
    left h left
    right l right
    next j down
    previous k up
    previous-tab "[" alt-left
    next-tab "]" alt-right
    toggle-focus tab
    reorder-down J
    reorder-up K
    sort-cycle o
    sort-reverse O
    toggle-frame f
    select space
    cut d
    copy-ref y
    clone Y
    paste-after p
    paste-before P
    insert ctrl-alt-i
    normal ctrl-alt-backspace
    send-escape alt-esc
    help "?"
    split ctrl-alt-p
    split-fullscreen ctrl-alt-enter
    split-detach ctrl-alt-m
    split-merge m
    add a
    rename r
    unlink u
    remove x
    stop s
    search "/"
    enter enter
    back esc
    detach q
    quit Q
    restart enter
    vimcp ctrl-alt-v
    vimcp-block ctrl-alt-shift-v
    vimcp-terminal ctrl-alt-super-v
    group-start StartLine ctrl-a ctrl-alt-left
    group-end EndLine ctrl-e ctrl-alt-right
}
commands {
    panel t
}
gestures double-escape-ms=300 hold-escape-ms=600
tree-columns 2 3 4 5 10
mouse selection
theme accent=blue active=green muted=darkgray notice=yellow error=red
icons nerd
plugin "~/path/to/plugins/example.lua"
```

- **Precedence & disabling**: Later layers override individual keys, commands,
  gesture values, theme fields, `tree-columns`, `mouse`, and `icons`. Supply an
  action with no arguments to disable it. Key modifiers support `ctrl-`,
  `alt-`, `super-` (`cmd-`), and `shift-`. Unknown nodes, actions, keys, or
  colors and same-mode key conflicts are rejected on validation.
- **Icons**: `nerd` (default, Nerd Font glyphs) or `plain` (`▸`, `$`) for
  terminals without Nerd Fonts — ideal to set per `--profile`.
- **Commands**: Plain executable names written as launcher scripts into
  `<state>.bin` (first on `PATH` inside panes). Every profile's commands are
  emitted, but a call applies only to the invoking client's own profile. Shell
  aliases or functions of the same name shadow them.
- **Gestures**: Double-press (default 300 ms, view and containers) or held
  (default 600 ms, view only) `Ctrl+Alt+Backspace` opens or raises navigation
  (never toggles). Set `double-escape-ms=0` or `hold-escape-ms=0` to disable
  either independently. Precise holds use kitty keyboard repeat/release events.
- **Profiles & resilience**: A profile decorates only its connected client;
  attaching or reloading a profile never runs automatic `update` hooks. A
  state-local override (`<state>.decoration.kdl`) wins over viewer profiles.
  Broken static reloads or broken live state overrides retain the previous
  working configuration. `reload` also re-reads Lua plugin files from disk.
- **Fullscreen settings editor (`Ctrl+Alt+,`)**: Opens global decoration in a
  private editor over the whole client. Saving and exiting validates and
  applies; a rejected edit preserves the live config and keeps the draft in
  `<config>/.edits/`.

## Terminals inside

Each pane emulates modern terminal capabilities and negotiates them cleanly
with the outer terminal on attach, restoring everything on exit:

- **Disambiguated keys**: Kitty keyboard protocol (disambiguate flag) and xterm
  `modifyOtherKeys`, per program and per screen, so combinations like
  `Shift+Enter` reach programs such as Pi accurately.
- **Keyboard layouts**: Modifier shortcuts (`ctrl`, `alt`, `super`) match base
  layout keys when reported by the outer terminal (so `Ctrl+Alt+K` works on
  non-Latin layouts such as Ukrainian).
- **Focus & theme queries**: Focus reporting (DEC 1004), terminal colors
  (OSC 10/11/4), and color scheme queries/updates (`CSI ? 996 n`, DEC 2031)
  proxied from the client that last typed into the pane.
- **Synchronized output (DEC 2026)**: Renders whole frames atomically, flushing
  after 200 ms if unclosed.
- **Pass-through signals**: Clipboard write (OSC 52, to the last typing client;
  clipboard reads are not forwarded), notifications (OSC 9, 777), progress
  (OSC 9;4, also shown beside the pane in navigation layouts as a percentage or
  `working`), bells (shown as `bell` until focused), and focused pane title.
- **Scrollback history**: Main screen keeps 10,000 rows per pane. Every client
  scrolls every pane independently (wheel moves 3 rows; Page Up/Down use that
  viewer's height; an edge indicator marks scroll position without overwriting
  text; new output does not yank a scrolled view; typing or pasting returns to
  live). At the live screen, wheel input goes to programs requesting mouse
  input or translates to arrows on the alternate screen. Focused pane history
  syncs to the outer terminal for native search without duplicates; `CSI 3 J`
  clears both. Full reset (`reset`, RIS) clears negotiated modes.

## Plugins

Lua 5.4 scripts return a table (trusted code, not sandboxed). Plugin lists
accumulate across layers; later plugins take precedence, and duplicate paths
load once. Paths resolve relative to their decoration file (or `~/`).

```lua
return {
  -- Custom Navigation Layout variants (appear as tabs in the visualization).
  navigation_layouts = {
    by_program = function(state, layout)
      -- state = { panes, frames, layouts, containers }
      -- Return sections/columns and items referencing panes/frames by id.
      return {
        columns = { ... },
      }
    end,
  },

  -- Custom split/view placement strategies inside a frame or viewer area.
  view_layouts = {
    columns = function(view)
      -- view = { area={x,y,w,h}, active (1-based), panes={{id,name}}, theme }
      return {
        areas = { [1] = { x=0, y=0, w=40, h=24 } },
        draw = { { x=0, y=0, text="…", style={fg=view.theme.accent} } },
      }
    end,
  },

  -- Explicit key handlers (may mutate state in place or return a new state).
  keys = {
    navigate = {
      n = function(state, client)
        -- client = { id, view, profile?, navigation={ tab, focus_pane } }
      end,
    },
  },

  -- Automatic reactive hooks (global and state decoration only; never profiles).
  update = function(state)
    return state
  end,
}
```

`print` reports a notice to the viewer. Helpers on global `nui`: `shell`,
`next_id(state)`, `create_pane(state, opts)`, `remove_pane(state, pane_id)`,
`stop_pane(state, pane_id)`, `rename_pane(state, pane_id, name)`, and
`focus(state, client_id, target)`.

[`plugins/example.lua`](plugins/example.lua) provides `columns`, `rows`, `bar`,
sample keybindings, and an automatic `update` hook that closes panes whose
shell exited with code 0.

## Run and commands

Without installing, run directly from the checkout:

```nu
cargo run --release -- attach
# In another terminal: attach to the same catalog and live panes.
./target/release/nui-neon attach
# Attach directly to a specific pane, frame, or layout group.
./target/release/nui-neon attach editor
# Same catalog, another client's decoration profile.
./target/release/nui-neon --profile work attach
```

The first attachment starts a background coordinator for that catalog
(`--state`). Closing a client disconnects only that viewer; all panes keep
running. When multiple differently sized clients view the same pane, its PTY
takes the size of the client that typed last.

### Try features in an isolated catalog

```nu
cargo run --locked --target-dir target/prototype -- --state ./target/lab/state.kdl --config ./target/lab/config attach
```

Stop a prototype server before switching releases with
`--state ./target/lab/state.kdl kill --apply`. Your default catalog is
unaffected.

### CLI commands

```nu
nui-neon list                    # List panes, layouts, and connected clients
nui-neon reload                  # Reload global/profile decoration and plugins
nui-neon kill                    # Observe only
nui-neon kill --apply            # Stop coordinator, all panes, and clients
nui-neon server                  # Foreground coordinator for debugging
nui-neon --repl                  # Interactive command builder
nui-neon attach --repl
nui-neon kill --repl
nui-neon call t                  # Inside a pane: run a decoration command
nui-neon pi-extension            # Print bundled Pi extension source
nui-neon skill                   # Print bundled agent skill as Markdown
```

Configuration commands (never start a server):

```nu
nui-neon config path             # Selected decoration file (default action)
nui-neon config show             # Pending draft, latest revision, or starter
nui-neon config init             # Preview creating an editable draft
nui-neon config init --apply     # Create a draft; never overwrite existing file
nui-neon config check            # Validate syntax, keys, and plugins
nui-neon --profile work config path
```

- `--state <state.kdl>` selects an independent catalog.
- `--config <dir>` selects the decoration root (shared by clients of a catalog;
  inherited by pane shells as `NUI_NEON_CONFIG`). `--profile <name>` is per
  client (pass explicitly inside shared panes).
- Inside a pane, `nui-neon attach <target>` switches the view of the client
  that last typed in that pane, routed via `NUI_NEON_STATE` and `NUI_NEON_PANE`.
- [`skills/nui-neon/SKILL.md`](skills/nui-neon/SKILL.md) documents the
  architecture, KDL schemas, and safe agent workflows (`nui-neon skill` prints
  it verbatim without modifying agent settings).
- **REPL**: Navigate options with `j`/`k` or arrows, `Enter` to select, `Esc`
  to go back or cancel. Shows the final command before `Apply? (N/y)` — only
  lowercase `y` executes (even if `--apply` was passed). Cancellation never
  starts a daemon or writes state.

## Install, update, uninstall

Install from crates.io, or use Binstall for a prebuilt GitHub Release binary:

```nu
cargo install nui-neon --locked
# Or with cargo-binstall:
cargo binstall nui-neon
nui-neon --version
```

Both install into Cargo's bin directory (typically `~/.cargo/bin`, on `PATH`).
For an unreleased checkout, run `cargo install --path . --locked`. To rebuild a
tagged release from a checkout, run `just update local-version`.

Lifecycle commands **observe by default**; `--apply` executes them:

```nu
nui-neon update                  # Preview update plan
nui-neon update --apply          # Install latest, then stop old servers
nui-neon update 0.3.1 --apply    # Install an exact version
nui-neon uninstall               # List everything that will be removed
nui-neon uninstall --apply       # Stop servers, remove binary, wipe data
```

Run outside nui-neon panes unless using `--relaunch`:

```nu
nui-neon update --apply --relaunch          # Update and reopen viewer in place
nui-neon update 0.13.2 --apply --relaunch   # Update to a specific version
```

- `update --apply` runs `cargo install --locked --force` and verifies the new
  binary before stopping old servers; a failed install leaves running servers
  untouched. Decoration and saved state (panes, frames, layouts) remain;
  running processes stop.
- `--relaunch` restarts only the current catalog, stops its running panes,
  disconnects other viewers, and reopens the initiating viewer in place with
  its catalog and profile (other catalogs stay running; pane and server must
  share the same Cargo install root).
- Client and server must match versions. After manual rebuilds, stop the old
  coordinator with `nui-neon kill --apply` (passing the same `--state` if set).
- **`uninstall` (`remove`) is destructive with no backup**: stops servers in
  default runtime locations, removes the managed Cargo binary, and deletes
  state, decoration, logs, cache, and sockets in XDG/default home locations.
  Custom paths must be passed explicitly (`--state`, `--config`); only those
  dedicated targets are removed, never parent directories, symlinks are not
  followed, and protected home/source paths are refused.
- `install [<version>] --apply` installs from an unmanaged dev binary and
  refuses to overwrite an existing managed install (use `update`). Managed root
  precedence: `CARGO_INSTALL_ROOT`, `CARGO_HOME`, `~/.cargo`.

## Versioning and releases

The project-local `justfile` requires `just` and Nushell. Version commands
require a clean `nui-neon/main` whose HEAD matches `origin`:

```nu
just check                            # Tests, lint, helper tests, package dry-run
just version patch                    # Preview only; no Git or file writes
just version minor --apply            # Bump, validate, commit, annotate local tag
just version major --apply --release  # Also push and publish GitHub Release
just update local-version             # Rebuild newest local tag and install
just update local-version --version=0.3.0
```

`update local-version` builds an export of the `nui-neon-<version>` tag (never
the working tree) using incremental artifacts in `target/local-version`,
verifies the installed version, and stops the default catalog's old server with
`nui-neon kill --apply` (leaving that step to you when run inside a pane).

Patch/minor/major bump only this package's version in `Cargo.toml` and
`Cargo.lock` (restored on failed checks), creating tag `nui-neon-<version>`.
`--apply` alone never pushes; `--release` pushes to this repo's GitHub origin
via `gh`'s active account without changing global Git credentials.

To publish an already prepared local version:

```nu
let tag = $"nui-neon-((open Cargo.toml).package.version)"
git -c credential.helper= -c 'credential.helper=!gh auth git-credential' push --atomic origin HEAD:refs/heads/nui-neon/main $"refs/tags/($tag)"
gh release create $tag --repo kindkitchen/nui-neon --verify-tag --title $tag --generate-notes --latest
```

**Publishing a GitHub Release is the only release trigger** (not pushing a
tag). CI verifies tests, lint, package contents, and Rust 1.95+, builds Apple
Silicon macOS, Intel macOS, and x86-64 Linux archives with `SHA256SUMS`,
smoke-tests them, attaches them to the release, and then publishes to
crates.io (using `CARGO_REGISTRY_TOKEN` or Trusted Publishing). Verify Binstall
uses your binaries directly with:

```nu
cargo binstall nui-neon --strategies crate-meta-data
```

## Checks and limits

```nu
just check
# Application checks alone:
cargo test --locked --all-targets -- --test-threads=1
cargo clippy --locked --all-targets -- -D warnings
```

Tests cover multi-client PTYs, shared and independent pane views, state-backed
navigation layouts (`search`, `tree`, `fs`, `list`, `visits`, `notifications`),
unified tabbed navigation visualization, split frames and divider resizing,
pure overlay containers and drag resizing, live KDL state edits, concurrent
startup, reconnect/restart, per-client profiles and decoration reload, CLI
config/skill/REPL workflows, Vimcp and mouse selection, Git status and Pi
session activities, and outer-terminal protocol negotiation (keys, layouts,
focus, colors, clipboard, titles, progress, history, screens).

PTY screen/scrollback content stays in memory: disconnect/reconnect preserves
it, server restart does not (state persists and restarts panes marked
`running`). No network transport. Per-client scroll positions stay in memory.
Background startup errors log to `<state>.server.log`.
