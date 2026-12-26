-- An example nui-neon plugin built purely over authoritative state.
--
-- Load it from global or state decoration (not a profile, for update hooks):
-- paths are relative to that decoration file, or from ~/:
--   plugin "~/path/to/plugins/example.lua"
--
-- navigation_layouts: by_program groups panes by their foreground program
-- view_layouts: columns, rows, and bar (a header bar naming panes over the active one)
-- keys in navigate:
--   n  create a new pane and link it into the first tree layout
--   c  cycle the active frame's view layout (default -> columns -> rows -> bar)
-- update: remove panes whose root process exited with code 0

local M = {}

local function split_view(view, axis, line)
  local a, n = view.area, #view.panes
  local start = axis == "w" and "x" or "y"
  local areas, draw = {}, {}
  if n == 0 then
    return { areas = areas, draw = draw }
  end
  for i = 1, n do
    local from = a[start] + (i - 1) * a[axis] // n
    local to = a[start] + i * a[axis] // n
    if i < n then
      to = to - 1
      if axis == "w" then
        for y = a.y, a.y + a.h - 1 do
          draw[#draw + 1] = { x = to, y = y, text = line, style = { fg = view.theme.muted or "darkgray" } }
        end
      else
        draw[#draw + 1] = { x = a.x, y = to, text = line:rep(a.w), style = { fg = view.theme.muted or "darkgray" } }
      end
    end
    local area = { x = a.x, y = a.y, w = a.w, h = a.h }
    area[start], area[axis] = from, math.max(0, to - from)
    areas[i] = area
  end
  return { areas = areas, draw = draw }
end

M.view_layouts = {
  columns = function(view) return split_view(view, "w", "│") end,
  rows = function(view) return split_view(view, "h", "─") end,
  bar = function(view)
    local a, x, draw = view.area, view.area.x, {}
    for i, pane in ipairs(view.panes) do
      local text = " " .. i .. " " .. pane.name .. " "
      draw[#draw + 1] = {
        x = x,
        y = a.y,
        text = text,
        style = { fg = view.theme.accent or "blue", reversed = i == view.active },
      }
      x = x + (utf8.len(text) or #text)
    end
    local area = { x = a.x, y = a.y + 1, w = a.w, h = math.max(0, a.h - 1) }
    return { areas = { [view.active] = area }, draw = draw }
  end,
}

M.navigation_layouts = {
  by_program = function(state, _layout)
    local groups = {}
    local order = {}
    for _, pane in ipairs(state.panes or {}) do
      local prog = pane.program or pane.command or "shell"
      if not groups[prog] then
        groups[prog] = {}
        order[#order + 1] = prog
      end
      groups[prog][#groups[prog] + 1] = {
        label = pane.name or prog,
        sub = pane.cwd or "",
        pane = pane.id,
      }
    end
    table.sort(order)
    local columns = {}
    for _, prog in ipairs(order) do
      columns[#columns + 1] = {
        title = prog,
        items = groups[prog],
      }
    end
    return { columns = columns }
  end,
}

local cycle = { [""] = "columns", columns = "rows", rows = "bar", bar = "" }

M.keys = {
  navigate = {
    n = function(state, client)
      local next_state, id = nui.create_pane(state, { command = nui.shell })
      print("created pane " .. tostring(id))
      if client and client.id then
        next_state = nui.focus(next_state, client.id, { pane = id })
      end
      return next_state
    end,
    c = function(state, client)
      if not client or not client.view or not client.view.frame then
        print("view a split frame to cycle its view layout")
        return state
      end
      for _, frame in ipairs(state.frames or {}) do
        if frame.id == client.view.frame then
          local next_name = cycle[frame.layout or ""] or "columns"
          if next_name == "" then
            frame.layout = nil
            print("frame " .. tostring(frame.id) .. " uses split layout")
          else
            frame.layout = next_name
            print("frame " .. tostring(frame.id) .. " placed as " .. next_name)
          end
          return state
        end
      end
      return state
    end,
  },
}

function M.update(state)
  local to_remove = {}
  for _, pane in ipairs(state.panes or {}) do
    if pane.status == "exited" and pane.exit == 0 then
      to_remove[#to_remove + 1] = pane.id
    end
  end
  for _, id in ipairs(to_remove) do
    state = nui.remove_pane(state, id)
  end
  return state
end

return M
