-- term_file_selector.moon
-- DOS / MDIR / Turbo Pascal inspired File & Folder Selector plugin for pyro.
-- Extensible via term_file_selector.open(opts):
--   opts.mode: "file" (default) | "folder" | "both"
--   opts.start_dir: starting directory path
--   opts.title: custom header title
--   opts.show_hidden: boolean (default false)
--   opts.on_select: optional callback fn(selected_path, is_dir)

M = {}

C =
  BLACK: 0
  BLUE: 1
  GREEN: 2
  CYAN: 3
  RED: 4
  MAGENTA: 5
  BROWN: 6
  LGRAY: 7
  DGRAY: 8
  LBLUE: 9
  LGREEN: 10
  LCYAN: 11
  LRED: 12
  LMAGENTA: 13
  YELLOW: 14
  WHITE: 15

state =
  open: false
  mode: "file"
  title: " Open File (MDIR) "
  cwd: "."
  entries: {}
  filtered: {}
  selected: 1
  scroll: 1
  filter: ""
  show_hidden: false
  on_select: nil
  cols: 88
  rows: 26

fmt_size = (sz) ->
  if sz < 1024
    string.format "%d B", sz
  elseif sz < 1024 * 1024
    string.format "%.1f KB", sz / 1024
  elseif sz < 1024 * 1024 * 1024
    string.format "%.1f MB", sz / (1024 * 1024)
  else
    string.format "%.2f GB", sz / (1024 * 1024 * 1024)

pad_right = (s, width) ->
  return "" if width <= 0
  str = tostring(s or "")
  n = #str
  return str\sub(1, width) if n >= width
  str .. string.rep(" ", width - n)

apply_filter = ->
  state.filtered = {}
  q = state.filter\lower!
  for e in *state.entries
    if state.show_hidden or e.name == ".." or e.name\sub(1, 1) ~= "."
      if q == "" or e.name\lower!\find(q, 1, true)
        table.insert state.filtered, e
  if #state.filtered == 0
    state.selected = 1
    state.scroll = 1
  else
    state.selected = #state.filtered if state.selected > #state.filtered
    state.selected = 1 if state.selected < 1

load_dir = (path) ->
  res = pyro.fs.list_dir path
  return false if not res or not res.ok
  state.cwd = res.path or path
  state.entries = {}
  parent = pyro.fs.parent state.cwd
  if parent
    table.insert state.entries, { name: "..", is_dir: true, size: 0, path: parent }
  for e in *(res.entries or {})
    table.insert state.entries, {
      name: e.name
      is_dir: e.is_dir
      size: e.size or 0
      path: pyro.fs.join(state.cwd, e.name)
    }
  state.filter = ""
  state.selected = 1
  state.scroll = 1
  apply_filter!
  true

render = ->
  return unless state.open
  cols, rows = state.cols, state.rows
  list_w = math.floor cols * 0.62
  info_x = list_w + 1
  info_w = cols - info_x - 1
  list_top = 3
  list_h = rows - 5

  pyro.tui.clear C.WHITE, C.BLUE
  pyro.tui.box 0, 0, cols, rows, state.title, C.LCYAN, C.BLUE, true

  -- Path header bar
  pyro.tui.fill 1, 1, cols - 2, 1, " ", C.BLACK, C.CYAN
  cwd_disp = state.cwd
  if #cwd_disp > cols - 10
    cwd_disp = "..." .. cwd_disp\sub(#cwd_disp - (cols - 13) + 1)
  pyro.tui.print 2, 1, "DIR: " .. cwd_disp, C.WHITE, C.CYAN

  -- Column & footer dividers
  pyro.tui.hline 1, 2, cols - 2, C.LCYAN, false
  pyro.tui.vline list_w, 2, rows - 4, C.LCYAN, false
  pyro.tui.hline 1, rows - 2, cols - 2, C.LCYAN, false

  -- Adjust scroll
  if state.selected < state.scroll
    state.scroll = state.selected
  elseif state.selected >= state.scroll + list_h
    state.scroll = state.selected - list_h + 1

  -- File list
  inner_w = list_w - 2
  for i = 0, list_h - 1
    idx = state.scroll + i
    row_y = list_top + i
    e = state.filtered[idx]
    if e
      is_sel = idx == state.selected
      bg = if is_sel then C.CYAN else C.BLUE
      fg = if is_sel
        if e.is_dir then C.YELLOW else C.WHITE
      else
        if e.is_dir then C.YELLOW else C.LGRAY
      tag = if e.is_dir then "<DIR>" else fmt_size(e.size)
      name_max = math.max 8, inner_w - 10
      name_disp = e.name
      if #name_disp > name_max
        name_disp = name_disp\sub(1, name_max - 1) .. "~"
      line = pad_right(name_disp, name_max) .. " " .. string.format("%8s", tag)
      pyro.tui.fill 1, row_y, inner_w, 1, " ", fg, bg
      pyro.tui.print 2, row_y, line, fg, bg
    else
      pyro.tui.fill 1, row_y, inner_w, 1, " ", C.WHITE, C.BLUE

  -- Right Info Pane
  pyro.tui.print info_x + 1, 3, "SELECTED ITEM", C.YELLOW, C.BLUE
  pyro.tui.hline info_x + 1, 4, info_w - 2, C.LBLUE, false
  sel = state.filtered[state.selected]
  if sel
    n = sel.name
    n = n\sub(1, info_w - 5) .. "..." if #n > info_w - 2
    pyro.tui.print info_x + 1, 5, n, C.WHITE, C.BLUE
    pyro.tui.print info_x + 1, 7, "Type: " .. (if sel.is_dir then "Directory" else "File"), C.LCYAN, C.BLUE
    if not sel.is_dir
      pyro.tui.print info_x + 1, 8, "Size: " .. fmt_size(sel.size), C.LGRAY, C.BLUE
  else
    pyro.tui.print info_x + 1, 5, "(no match)", C.LRED, C.BLUE

  pyro.tui.print info_x + 1, 11, "MODE / FILTER", C.YELLOW, C.BLUE
  pyro.tui.hline info_x + 1, 12, info_w - 2, C.LBLUE, false
  pyro.tui.print info_x + 1, 13, "Mode: " .. state.mode, C.LGRAY, C.BLUE
  pyro.tui.print info_x + 1, 14, "Hidden: " .. (if state.show_hidden then "ON" else "OFF"), C.LGRAY, C.BLUE
  pyro.tui.print info_x + 1, 16, "Filter:", C.LCYAN, C.BLUE
  fdisp = if state.filter ~= "" then state.filter else "(type to search)"
  fdisp = fdisp\sub(1, info_w - 2) if #fdisp > info_w - 2
  pyro.tui.print info_x + 1, 17, fdisp, (if state.filter ~= "" then C.YELLOW else C.DGRAY), C.BLUE

  count_str = string.format "%d / %d items", state.selected, #state.filtered
  pyro.tui.print info_x + 1, rows - 4, count_str, C.LCYAN, C.BLUE

  -- Footer shortcut bar
  pyro.tui.fill 1, rows - 1, cols - 2, 1, " ", C.LGRAY, C.BLACK
  help = "Enter:Open  Bksp:Up  Tab:Drive  Space:PickDir  Ctrl+H:Hidden  Esc:Close"
  help = help\sub(1, cols - 4) if #help > cols - 4
  pyro.tui.print 2, rows - 1, help, C.LGRAY, C.BLACK

finish_select = (item) ->
  cb = state.on_select
  state.open = false
  pyro.tui.close!
  if cb
    cb item.path, item.is_dir
  elseif item.is_dir
    pyro.workspace.add_folder item.path
  else
    pyro.workspace.open item.path

on_key = (ev) ->
  return unless state.open
  k = ev.key
  list_h = state.rows - 5
  total = #state.filtered

  switch k
    when "Escape"
      if state.filter ~= ""
        state.filter = ""
        apply_filter!
        render!
      else
        state.open = false
        pyro.tui.close!
      return
    when "Up"
      state.selected -= 1 if state.selected > 1
    when "Down"
      state.selected += 1 if state.selected < total
    when "PageUp"
      state.selected = math.max 1, state.selected - list_h
    when "PageDown"
      state.selected = math.min math.max(1, total), state.selected + list_h
    when "Home"
      state.selected = 1
    when "End"
      state.selected = math.max 1, total
    when "Backspace"
      if state.filter ~= ""
        state.filter = state.filter\sub(1, #state.filter - 1)
        apply_filter!
      else
        p = pyro.fs.parent state.cwd
        load_dir p if p
    when "Tab"
      drives = pyro.fs.drives!
      if drives and #drives > 1
        cur_idx = 1
        cwd_low = state.cwd\lower!
        for i, d in ipairs drives
          if cwd_low\sub(1, #d) == d\lower!
            cur_idx = i
            break
        next_d = drives[(cur_idx % #drives) + 1]
        load_dir next_d
    when "Enter"
      sel = state.filtered[state.selected]
      if sel
        if sel.is_dir
          load_dir sel.path
        elseif state.mode ~= "folder"
          finish_select sel
          return
    when "Space"
      sel = state.filtered[state.selected]
      if sel and sel.is_dir and (state.mode == "folder" or state.mode == "both")
        target = if sel.name == ".." then { path: state.cwd, is_dir: true } else sel
        finish_select target
        return
    else
      if ev.ctrl and ev.text and ev.text\lower! == "h"
        -- m2-02: Ctrl+H toggles hidden files, the same key the SFTP panes use.
        -- "." used to do this while the filter was empty, which made it
        -- impossible to filter for names starting with a dot (two actions on
        -- one key in one context); "." now always types into the filter.
        state.show_hidden = not state.show_hidden
        apply_filter!
      elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
        state.filter ..= ev.text
        apply_filter!
  render!

M.open = (opts) ->
  opts or= {}
  state.mode = opts.mode or "file"
  state.title = opts.title or (if state.mode == "folder" then " Select Folder (MDIR) " else " Open File (MDIR) ")
  state.show_hidden = opts.show_hidden or false
  state.on_select = opts.on_select
  state.cols = opts.cols or 88
  state.rows = opts.rows or 26

  start = opts.start_dir
  if not start or start == ""
    cur = pyro.buffer.path!
    start = pyro.fs.parent(cur) if cur
  if not start or start == ""
    start = pyro.fs.cwd!

  load_dir start
  state.open = true
  -- m2-05: F1 shows this selector's rows while it owns the keyboard.
  -- m2-07: explicit TUI kind — fixed grid Popup TUI.
  pyro.tui.open { kind: "popup", cols: state.cols, rows: state.rows, window: opts.window or false, context: "popup.term_file_selector", title: state.title\gsub("^%s+", "")\gsub("%s+$", "") }, on_key
  render!

pyro.command "open", (-> M.open { mode: "file" }), "MDIR: Open File (TUI Selector)"

pyro.command "open_window", (-> M.open { mode: "file", window: true }), "MDIR: Open File (Independent TUI Window)"

pyro.command "open_folder", (-> M.open { mode: "folder" }), "MDIR: Add Folder to Project (TUI Selector)"

M.on_deactivate = ->
  if state.open
    state.open = false
    pyro.tui.close!
  state.entries = {}
  state.filtered = {}
  state.on_select = nil

_G.term_file_selector = M
M
