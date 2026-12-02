-- ftp_sftp.moon
-- FileZilla-inspired FTP / SFTP Dual-Pane Client & Site Manager (1st-party plugin).
-- All Site Manager destinations, password storage, and Dual-Pane Tab UI live here.

moon = require "moonscript.base"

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

DEFAULT_FTP_HOSTS = [[-- pyro FTP / SFTP Sites
{
  { name: "Local SFTP", protocol: "sftp", host: "127.0.0.1", port: 22, user: "", password: "", identity_file: "" }
}
]]

ui =
  open: false
  mode: "list" -- "list" | "form"
  edit_idx: nil
  hosts: {}
  filtered: {}
  selected: 1
  scroll: 1
  filter: ""
  status_msg: ""
  form_idx: 1
  form:
    name: ""
    protocol: "sftp"
    host: ""
    port: "22"
    user: ""
    password: ""
    identity_file: ""
  cols: 88
  rows: 26

hosts_file_path = ->
  pyro.fs.join pyro.fs.config_dir!, "ftp_hosts.moon"

quote_moon_str = (s) ->
  escaped = (s or "")\gsub("\\", "\\\\")\gsub("\"", "\\\"")
  "\"#{escaped}\""

save_hosts = ->
  lines = { "-- pyro FTP / SFTP Sites", "{" }
  for h in *ui.hosts
    port_num = tonumber(h.port) or (if h.protocol == "ftp" then 21 else 22)
    table.insert lines, "  { name: #{quote_moon_str h.name}, protocol: #{quote_moon_str h.protocol}, host: #{quote_moon_str h.host}, port: #{port_num}, user: #{quote_moon_str h.user}, password: #{quote_moon_str h.password}, identity_file: #{quote_moon_str h.identity_file} }"
  table.insert lines, "}"
  pyro.fs.write_text hosts_file_path!, table.concat(lines, "\n") .. "\n"

load_hosts = ->
  path = hosts_file_path!
  raw = pyro.fs.read_text path
  if not raw
    pyro.fs.write_text path, DEFAULT_FTP_HOSTS
    raw = DEFAULT_FTP_HOSTS
  fn, err = moon.loadstring raw, "@ftp_hosts.moon"
  if not fn
    ui.status_msg = "Parse error: #{tostring err}"
    ui.hosts = {}
    return
  ok, res = pcall fn
  if ok and type(res) == "table"
    ui.hosts = {}
    for item in *res
      if type(item) == "table" and item.host and item.host ~= ""
        proto = if tostring(item.protocol or "sftp")\lower! == "ftp" then "ftp" else "sftp"
        table.insert ui.hosts, {
          name: tostring(item.name or item.host)
          protocol: proto
          host: tostring(item.host)
          port: tonumber(item.port) or (if proto == "ftp" then 21 else 22)
          user: tostring(item.user or "")
          password: tostring(item.password or "")
          identity_file: tostring(item.identity_file or "")
        }
  else
    ui.status_msg = "Runtime error: #{tostring res}" unless ok
    ui.hosts = {}

pad_right = (s, width) ->
  return "" if width <= 0
  str = tostring(s or "")
  n = #str
  return str\sub(1, width) if n >= width
  str .. string.rep(" ", width - n)

fmt_size = (sz) ->
  return "<DIR>" unless sz
  if sz < 1024
    "#{sz}B"
  elseif sz < 1024 * 1024
    string.format "%.1fK", sz / 1024
  else
    string.format "%.1fM", sz / (1024 * 1024)

join_remote = (base, name) ->
  return name if not base or base == "" or base == "."
  if base\sub(#base) == "/"
    base .. name
  else
    base .. "/" .. name

parent_remote = (p) ->
  return "/" if not p or p == "" or p == "/"
  clean = if #p > 1 and p\sub(#p) == "/" then p\sub(1, #p - 1) else p
  idx = clean\match "^.*()/"
  return "/" if not idx or idx <= 1
  clean\sub 1, idx - 1

-- Dual-pane Tab Session Runner
open_transfer_tab = (entry) ->
  return unless entry and entry.host and entry.host ~= ""
  label = if entry.name and entry.name ~= "" then entry.name else entry.host
  proto = entry.protocol or "sftp"

  sess =
    term_id: nil
    xfer_id: nil
    cols: 100
    rows: 30
    active_pane: "local" -- "local" | "remote"
    local_cwd: pyro.fs.cwd!
    local_entries: {}
    local_sel: 1
    local_scroll: 1
    remote_cwd: "/"
    remote_entries: {}
    remote_sel: 1
    remote_scroll: 1
    prompt_mode: nil -- nil | "mkdir" | "rename"
    prompt_text: ""
    rename_from: ""
    status: "Connecting to #{proto}://#{entry.host}..."

  load_local = (dir) ->
    res = pyro.fs.list_dir dir
    return unless res and res.ok
    sess.local_cwd = res.path or dir
    sess.local_entries = {}
    par = pyro.fs.parent sess.local_cwd
    if par
      table.insert sess.local_entries, { name: "..", is_dir: true, size: 0 }
    for e in *(res.entries or {})
      table.insert sess.local_entries, e
    sess.local_sel = 1
    sess.local_scroll = 1

  draw_tab = ->
    return unless sess.term_id
    cols = math.max sess.cols, 60
    rows = math.max sess.rows, 14
    half = math.floor cols / 2
    list_h = rows - 6
    buf = { "\x1b[?25l\x1b[H" }

    -- Header bar
    hdr = " [#{proto\upper!}] #{label} (#{entry.host}:#{entry.port}) | Tab:Pane u:Up d:Dn g:Go o:Open m:Mkdir f:Ren Del:Rm r:Ref "
    table.insert buf, "\x1b[1;37;44m" .. pad_right(hdr, cols) .. "\x1b[0m\r\n"

    -- Pane titles
    l_style = if sess.active_pane == "local" then "\x1b[1;33;44m" else "\x1b[37;40m"
    r_style = if sess.active_pane == "remote" then "\x1b[1;33;44m" else "\x1b[37;40m"
    l_hdr = pad_right(" LOCAL: #{sess.local_cwd}", half - 1)
    r_hdr = pad_right(" REMOTE: #{sess.remote_cwd}", cols - half)
    table.insert buf, "#{l_style}#{l_hdr}\x1b[0m|#{r_style}#{r_hdr}\x1b[0m\r\n"

    -- Adjust scrolls
    if sess.local_sel < sess.local_scroll
      sess.local_scroll = sess.local_sel
    elseif sess.local_sel >= sess.local_scroll + list_h
      sess.local_scroll = sess.local_sel - list_h + 1
    if sess.remote_sel < sess.remote_scroll
      sess.remote_scroll = sess.remote_sel
    elseif sess.remote_sel >= sess.remote_scroll + list_h
      sess.remote_scroll = sess.remote_sel - list_h + 1

    blank_l = string.rep(" ", math.max(half - 1, 0))
    blank_r = string.rep(" ", math.max(cols - half, 0))
    for i = 0, list_h - 1
      li = sess.local_scroll + i
      ri = sess.remote_scroll + i
      le = sess.local_entries[li]
      re = sess.remote_entries[ri]

      l_txt = if le
        tag = if le.is_dir then "/" else ""
        sz = if le.is_dir then "<DIR>" else fmt_size(le.size)
        pad_right(" #{pad_right(le.name .. tag, math.max(half - 10, 10))} #{sz}", half - 1)
      else
        blank_l

      r_txt = if re
        tag = if re.is_dir then "/" else ""
        sz = if re.is_dir then "<DIR>" else fmt_size(re.size)
        pad_right(" #{pad_right(re.name .. tag, math.max(cols - half - 9, 10))} #{sz}", cols - half)
      else
        blank_r

      l_col = if li == sess.local_sel
        if sess.active_pane == "local" then "\x1b[30;46m" else "\x1b[37;44m"
      elseif le and le.is_dir
        "\x1b[33m"
      else
        "\x1b[37m"

      r_col = if ri == sess.remote_sel
        if sess.active_pane == "remote" then "\x1b[30;46m" else "\x1b[37;44m"
      elseif re and re.is_dir
        "\x1b[33m"
      else
        "\x1b[37m"

      table.insert buf, "#{l_col}#{l_txt}\x1b[0m|#{r_col}#{r_txt}\x1b[0m\r\n"

    table.insert buf, "\x1b[36m" .. string.rep("-", cols) .. "\x1b[0m\r\n"
    bot_line = if sess.prompt_mode == "mkdir"
      " New Remote Dir: #{sess.prompt_text}_   (Enter:Create  Esc:Cancel)"
    elseif sess.prompt_mode == "rename"
      " Rename '#{sess.rename_from}' -> #{sess.prompt_text}_   (Enter:Apply  Esc:Cancel)"
    elseif sess.prompt_mode == "goto_local"
      " Go to Local Path: #{sess.prompt_text}_   (Enter:Open  Esc:Cancel)"
    elseif sess.prompt_mode == "goto_remote"
      " Go to Remote Path: #{sess.prompt_text}_   (Enter:Open  Esc:Cancel)"
    elseif sess.prompt_mode == "confirm_upload"
      " Upload '#{sess.confirm_xfer and sess.confirm_xfer.name or ''}' -> remote? (Enter/y:Upload  Esc/n:Cancel)"
    elseif sess.prompt_mode == "confirm_download"
      " Download '#{sess.confirm_xfer and sess.confirm_xfer.name or ''}' -> local? (Enter/y:Download  Esc/n:Cancel)"
    else
      " #{sess.status}"
    table.insert buf, "\x1b[1;32m" .. pad_right(bot_line, cols) .. "\x1b[0m\x1b[K"
    pyro.term.write sess.term_id, table.concat(buf)

  load_local sess.local_cwd

  connect_remote = ->
    return if sess.xfer_id
    sess.status = "Connecting to #{entry.host}:#{entry.port}..."
    cid, err = pyro.sftp.connect
      protocol: proto
      host: entry.host
      port: tonumber(entry.port) or (if proto == "ftp" then 21 else 22)
      user: entry.user or ""
      password: entry.password or ""
      identity_file: if entry.identity_file and entry.identity_file ~= "" then entry.identity_file else nil
      on_event: (ev) ->
        if ev.type == "connected"
          sess.remote_cwd = ev.cwd or "/"
          sess.status = "Connected (#{sess.remote_cwd}). Loading directory..."
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd
        elseif ev.type == "dir_listed"
          sess.remote_cwd = ev.path or sess.remote_cwd
          sess.remote_entries = { { name: "..", is_dir: true, size: 0 } }
          for e in *(ev.entries or {})
            table.insert sess.remote_entries, e
          sess.remote_sel = 1
          sess.remote_scroll = 1
          sess.status = "Ready (#{#sess.remote_entries - 1} items in #{sess.remote_cwd})"
        elseif ev.type == "transfer_done"
          sess.status = "Done: #{ev.op} #{ev.path} (#{ev.bytes} bytes)"
          load_local sess.local_cwd
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd if sess.xfer_id
        elseif ev.type == "op_ok"
          sess.status = "OK: #{ev.op} #{ev.detail}"
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd if sess.xfer_id
        elseif ev.type == "error"
          sess.status = "Error (#{ev.op}): #{ev.message}"
        elseif ev.type == "closed"
          sess.xfer_id = nil
          sess.status = "Disconnected. Press r or F5 to reconnect."
        draw_tab!
    if not cid
      sess.status = "Connect failed: #{tostring err}"
    else
      sess.xfer_id = cid
    draw_tab!

  sess.term_id = pyro.term.create
    title: "#{proto}: #{label}"
    cols: 100
    rows: 30
    on_resize: (tid, c, r) ->
      sess.cols = c
      sess.rows = r
      draw_tab!
    on_close: (tid) ->
      if sess.xfer_id
        pyro.sftp.close sess.xfer_id
        sess.xfer_id = nil
    on_input: (tid, bytes) ->
      if sess.prompt_mode == "confirm_upload" or sess.prompt_mode == "confirm_download"
        mode = sess.prompt_mode
        xf = sess.confirm_xfer
        if bytes == "\r" or bytes == "y" or bytes == "Y"
          sess.prompt_mode = nil
          sess.confirm_xfer = nil
          if xf and sess.xfer_id
            if mode == "confirm_upload"
              sess.status = "Uploading #{xf.name} -> #{xf.rpath}..."
              pyro.sftp.put sess.xfer_id, xf.lpath, xf.rpath
            else
              sess.status = "Downloading #{xf.name} -> #{xf.lpath}..."
              pyro.sftp.get sess.xfer_id, xf.rpath, xf.lpath
        elseif bytes == "\x1b" or bytes == "n" or bytes == "N"
          sess.prompt_mode = nil
          sess.confirm_xfer = nil
          sess.status = "Transfer cancelled."
        draw_tab!
        return
      elseif sess.prompt_mode
        if bytes == "\x1b"
          sess.prompt_mode = nil
          sess.prompt_text = ""
        elseif bytes == "\r"
          val = sess.prompt_text\match "^%s*(.-)%s*$"
          mode = sess.prompt_mode
          sess.prompt_mode = nil
          sess.prompt_text = ""
          if val and val ~= ""
            if mode == "goto_local"
              load_local val
              sess.status = "Local: #{sess.local_cwd}"
            elseif sess.xfer_id
              if mode == "mkdir"
                target = join_remote sess.remote_cwd, val
                sess.status = "Creating #{target}..."
                pyro.sftp.mkdir sess.xfer_id, target
              elseif mode == "rename"
                from_p = join_remote sess.remote_cwd, sess.rename_from
                to_p = join_remote sess.remote_cwd, val
                sess.status = "Renaming #{sess.rename_from} -> #{val}..."
                pyro.sftp.rename sess.xfer_id, from_p, to_p
              elseif mode == "goto_remote"
                sess.status = "Listing #{val}..."
                pyro.sftp.list_dir sess.xfer_id, val
        elseif bytes == "\x7f"
          sess.prompt_text = sess.prompt_text\sub(1, #sess.prompt_text - 1) if #sess.prompt_text > 0
        elseif #bytes >= 1 and bytes\byte(1) >= 32 and bytes\byte(1) ~= 127
          sess.prompt_text ..= bytes
        draw_tab!
        return

      step_page = math.max(sess.rows - 8, 5)
      if bytes == "\t"
        sess.active_pane = if sess.active_pane == "local" then "remote" else "local"
      elseif bytes == "\x1b[A" -- Up
        if sess.active_pane == "local"
          sess.local_sel -= 1 if sess.local_sel > 1
        else
          sess.remote_sel -= 1 if sess.remote_sel > 1
      elseif bytes == "\x1b[B" -- Down
        if sess.active_pane == "local"
          sess.local_sel += 1 if sess.local_sel < #sess.local_entries
        else
          sess.remote_sel += 1 if sess.remote_sel < #sess.remote_entries
      elseif bytes == "\x1b[5~" -- PageUp
        if sess.active_pane == "local"
          sess.local_sel = math.max 1, sess.local_sel - step_page
        else
          sess.remote_sel = math.max 1, sess.remote_sel - step_page
      elseif bytes == "\x1b[6~" -- PageDown
        if sess.active_pane == "local"
          sess.local_sel = math.min math.max(1, #sess.local_entries), sess.local_sel + step_page
        else
          sess.remote_sel = math.min math.max(1, #sess.remote_entries), sess.remote_sel + step_page
      elseif bytes == "\x1b[H" -- Home
        if sess.active_pane == "local" then sess.local_sel = 1 else sess.remote_sel = 1
      elseif bytes == "\x1b[F" -- End
        if sess.active_pane == "local"
          sess.local_sel = math.max 1, #sess.local_entries
        else
          sess.remote_sel = math.max 1, #sess.remote_entries
      elseif bytes == "\r" -- Enter
        if sess.active_pane == "local"
          e = sess.local_entries[sess.local_sel]
          if e and e.is_dir
            next_p = if e.name == ".." then (pyro.fs.parent(sess.local_cwd) or sess.local_cwd) else pyro.fs.join(sess.local_cwd, e.name)
            load_local next_p
          elseif e and not e.is_dir and sess.xfer_id
            sess.prompt_mode = "confirm_upload"
            sess.confirm_xfer = {
              name: e.name
              lpath: pyro.fs.join(sess.local_cwd, e.name)
              rpath: join_remote(sess.remote_cwd, e.name)
            }
        else
          e = sess.remote_entries[sess.remote_sel]
          if e and e.is_dir and sess.xfer_id
            next_p = if e.name == ".." then parent_remote(sess.remote_cwd) else join_remote(sess.remote_cwd, e.name)
            sess.status = "Listing #{next_p}..."
            pyro.sftp.list_dir sess.xfer_id, next_p
          elseif e and not e.is_dir and sess.xfer_id
            sess.prompt_mode = "confirm_download"
            sess.confirm_xfer = {
              name: e.name
              lpath: pyro.fs.join(sess.local_cwd, e.name)
              rpath: join_remote(sess.remote_cwd, e.name)
            }
      elseif bytes == "\x7f" -- Backspace
        if sess.active_pane == "local"
          par = pyro.fs.parent sess.local_cwd
          load_local(par) if par
        elseif sess.xfer_id
          pyro.sftp.list_dir sess.xfer_id, parent_remote(sess.remote_cwd)
      elseif bytes == "u" or bytes == "U"
        if sess.xfer_id
          e = sess.local_entries[sess.local_sel]
          if e and not e.is_dir
            lpath = pyro.fs.join sess.local_cwd, e.name
            rpath = join_remote sess.remote_cwd, e.name
            sess.status = "Uploading #{e.name} -> #{rpath}..."
            pyro.sftp.put sess.xfer_id, lpath, rpath
      elseif bytes == "d" or bytes == "D"
        if sess.xfer_id
          e = sess.remote_entries[sess.remote_sel]
          if e and not e.is_dir
            rpath = join_remote sess.remote_cwd, e.name
            lpath = pyro.fs.join sess.local_cwd, e.name
            sess.status = "Downloading #{e.name} -> #{lpath}..."
            pyro.sftp.get sess.xfer_id, rpath, lpath
      elseif bytes == "r" or bytes == "R" or bytes == "\x1b[15~" or bytes == "\x12"
        load_local sess.local_cwd
        if sess.xfer_id
          sess.status = "Refreshing #{sess.remote_cwd}..."
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd
        else
          connect_remote!
      elseif bytes == "g" or bytes == "G"
        if sess.active_pane == "local"
          sess.prompt_mode = "goto_local"
          sess.prompt_text = sess.local_cwd
        elseif sess.xfer_id
          sess.prompt_mode = "goto_remote"
          sess.prompt_text = sess.remote_cwd
      elseif bytes == "o" or bytes == "O"
        if sess.active_pane == "local"
          e = sess.local_entries[sess.local_sel]
          if e and not e.is_dir
            lpath = pyro.fs.join sess.local_cwd, e.name
            pyro.open_file lpath
            sess.status = "Opened in editor: #{e.name}"
      elseif bytes == "m" or bytes == "M"
        if sess.xfer_id
          sess.prompt_mode = "mkdir"
          sess.prompt_text = ""
      elseif bytes == "f" or bytes == "F"
        if sess.active_pane == "remote" and sess.xfer_id
          e = sess.remote_entries[sess.remote_sel]
          if e and e.name ~= ".."
            sess.prompt_mode = "rename"
            sess.rename_from = e.name
            sess.prompt_text = e.name
      elseif bytes == "\x1b[3~" -- Delete selected remote item
        if sess.active_pane == "remote" and sess.xfer_id
          e = sess.remote_entries[sess.remote_sel]
          if e and e.name ~= ".."
            rpath = join_remote sess.remote_cwd, e.name
            sess.status = "Removing #{rpath}..."
            pyro.sftp.remove sess.xfer_id, rpath, e.is_dir
      draw_tab!

  connect_remote!

-- Site Manager Sub-GUI
apply_filter = ->
  ui.filtered = {}
  q = ui.filter\lower!
  for idx, h in ipairs ui.hosts
    if q == "" or "#{h.name} #{h.protocol} #{h.user} #{h.host}:#{h.port}"\lower!\find(q, 1, true)
      table.insert ui.filtered, { idx: idx, host: h }
  if #ui.filtered == 0
    ui.selected = 1
    ui.scroll = 1
  else
    ui.selected = #ui.filtered if ui.selected > #ui.filtered
    ui.selected = 1 if ui.selected < 1

render_ui = ->
  return unless ui.open
  cols, rows = ui.cols, ui.rows
  list_w = math.floor cols * 0.58
  info_x = list_w + 1
  info_w = cols - info_x - 1
  title = if ui.mode == "form" then " FTP / SFTP Site Form " else " FTP / SFTP Site Manager (Ctrl+Alt+F) "

  pyro.tui.clear C.LGRAY, C.BLUE
  pyro.tui.box 0, 0, cols, rows, title, C.LCYAN, C.BLUE, true

  if ui.mode == "list"
    pyro.tui.vline list_w, 2, rows - 5, C.LCYAN, false
    pyro.tui.print 2, 1, "Filter: #{pad_right(ui.filter .. '_', list_w - 11)}", C.LCYAN, C.BLUE
    pyro.tui.print info_x + 1, 1, "Site Details", C.YELLOW, C.BLUE
    pyro.tui.hline 1, 2, cols - 2, C.LCYAN, false

    list_rows = rows - 6
    if ui.selected < ui.scroll
      ui.scroll = ui.selected
    elseif ui.selected >= ui.scroll + list_rows
      ui.scroll = ui.selected - list_rows + 1

    for i = 0, list_rows - 1
      idx = ui.scroll + i
      y = 3 + i
      item = ui.filtered[idx]
      if item
        h = item.host
        is_sel = idx == ui.selected
        fg = if is_sel then C.WHITE else C.LGRAY
        bg = if is_sel then C.CYAN else C.BLUE
        marker = if is_sel then "> " else "  "
        line = "#{marker}[#{h.protocol\upper!}] #{pad_right(h.name, 16)} #{h.host}"
        pyro.tui.print 2, y, pad_right(line, list_w - 3), fg, bg

    cur = ui.filtered[ui.selected]
    if cur
      h = cur.host
      pyro.tui.print info_x + 1, 4, "Name : #{pad_right(h.name, info_w - 9)}", C.WHITE, C.BLUE
      pyro.tui.print info_x + 1, 5, "Proto: #{h.protocol\upper!}", C.LGREEN, C.BLUE
      pyro.tui.print info_x + 1, 6, "Host : #{pad_right(h.host, info_w - 9)}", C.LCYAN, C.BLUE
      pyro.tui.print info_x + 1, 7, "Port : #{h.port}", C.LGRAY, C.BLUE
      pyro.tui.print info_x + 1, 8, "User : #{pad_right(h.user ~= '' and h.user or 'anonymous', info_w - 9)}", C.LGRAY, C.BLUE
      pw_disp = if h.password ~= "" then string.rep("*", math.min(#h.password, 12)) else "(none)"
      pyro.tui.print info_x + 1, 9, "Pass : #{pad_right(pw_disp, info_w - 9)}", C.LGRAY, C.BLUE
    else
      pyro.tui.print info_x + 1, 4, "No sites match.", C.DGRAY, C.BLUE

    pyro.tui.print info_x + 1, 12, "Shortcuts:", C.YELLOW, C.BLUE
    pyro.tui.print info_x + 1, 13, "[Enter]  Open Transfer Tab", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 14, "[Ctrl+N] New Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 15, "[Ctrl+E] Edit Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 16, "[Ctrl+K] Clone Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 17, "[Ctrl+D] Delete Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 18, "[Esc]    Close", C.LGRAY, C.BLUE

  elseif ui.mode == "form"
    fields = {
      { key: "name", label: "Site Name     ", secret: false }
      { key: "protocol", label: "Protocol (sftp/ftp)", secret: false }
      { key: "host", label: "Host / IP     ", secret: false }
      { key: "port", label: "Port (22/21)  ", secret: false }
      { key: "user", label: "Username      ", secret: false }
      { key: "password", label: "Password      ", secret: true }
      { key: "identity_file", label: "Key File Path ", secret: false }
    }
    pyro.tui.print 4, 3, "Site Settings (Tab/Up/Down to move, Enter to save):", C.WHITE, C.BLUE
    for i, f in ipairs fields
      raw_val = ui.form[f.key] or ""
      disp = if f.secret then string.rep("*", #raw_val) else raw_val
      active = i == ui.form_idx
      fg = if active then C.YELLOW else C.LGRAY
      bg = if active then C.CYAN else C.BLUE
      suffix = if active then "_" else ""
      pyro.tui.print 4, 5 + (i - 1) * 2, "#{pad_right(f.label, 19)}: #{pad_right(disp .. suffix, cols - 28)}", fg, bg
    pyro.tui.print 4, 20, "[Tab/Down] Next   [Enter] Save Site   [Esc] Cancel", C.LCYAN, C.BLUE

  pyro.tui.hline 1, rows - 3, cols - 2, C.LCYAN, false
  msg = if ui.status_msg ~= "" then ui.status_msg else "Config: #{hosts_file_path!}"
  pyro.tui.print 2, rows - 2, pad_right(msg, cols - 4), C.YELLOW, C.BLUE

close_ui = ->
  ui.open = false
  pyro.tui.close!

on_key = (ev) ->
  return unless ui.open
  key = ev.key

  if ui.mode == "form"
    field_keys = { "name", "protocol", "host", "port", "user", "password", "identity_file" }
    cur_k = field_keys[ui.form_idx]
    if key == "Escape"
      ui.edit_idx = nil
      ui.mode = "list"
    elseif key == "Tab" or key == "Down"
      ui.form_idx = (ui.form_idx % #field_keys) + 1
    elseif key == "Up"
      ui.form_idx = if ui.form_idx <= 1 then #field_keys else ui.form_idx - 1
    elseif key == "Enter"
      if ui.form.host\match("%S")
        proto = if (ui.form.protocol or "sftp")\lower! == "ftp" then "ftp" else "sftp"
        entry =
          name: if ui.form.name\match("%S") then ui.form.name else ui.form.host
          protocol: proto
          host: ui.form.host\match "^%s*(.-)%s*$"
          port: tonumber(ui.form.port) or (if proto == "ftp" then 21 else 22)
          user: ui.form.user\match "^%s*(.-)%s*$"
          password: ui.form.password or ""
          identity_file: ui.form.identity_file\match "^%s*(.-)%s*$"
        if ui.edit_idx and ui.hosts[ui.edit_idx]
          ui.hosts[ui.edit_idx] = entry
        else
          table.insert ui.hosts, entry
        ui.edit_idx = nil
        save_hosts!
        apply_filter!
        ui.selected = #ui.filtered if ui.selected > #ui.filtered
        ui.mode = "list"
        ui.status_msg = "Saved '#{entry.name}'"
      else
        ui.status_msg = "Host is required."
    elseif key == "Backspace"
      v = ui.form[cur_k] or ""
      ui.form[cur_k] = v\sub(1, #v - 1) if #v > 0
    elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
      ui.form[cur_k] = (ui.form[cur_k] or "") .. ev.text
    render_ui!
    return

  ctrl_ch = if ev.ctrl and ev.text then ev.text\lower! else nil
  if key == "Escape"
    close_ui!
    return
  elseif key == "Up"
    ui.selected -= 1 if ui.selected > 1
  elseif key == "Down"
    ui.selected += 1 if ui.selected < #ui.filtered
  elseif key == "PageUp"
    ui.selected = math.max(1, ui.selected - 10)
  elseif key == "PageDown"
    ui.selected = math.min(#ui.filtered, ui.selected + 10) if #ui.filtered > 0
  elseif key == "Home"
    ui.selected = 1 if #ui.filtered > 0
  elseif key == "End"
    ui.selected = #ui.filtered if #ui.filtered > 0
  elseif key == "Enter"
    cur = ui.filtered[ui.selected]
    if cur
      close_ui!
      open_transfer_tab cur.host
      return
  elseif ctrl_ch == "n"
    ui.mode = "form"
    ui.edit_idx = nil
    ui.form_idx = 1
    ui.form = { name: "", protocol: "sftp", host: "", port: "22", user: "", password: "", identity_file: "" }
  elseif ctrl_ch == "e"
    cur = ui.filtered[ui.selected]
    if cur
      h = cur.host
      ui.mode = "form"
      ui.edit_idx = cur.idx
      ui.form_idx = 1
      ui.form = {
        name: h.name or ""
        protocol: h.protocol or "sftp"
        host: h.host or ""
        port: tostring(h.port or 22)
        user: h.user or ""
        password: h.password or ""
        identity_file: h.identity_file or ""
      }
  elseif ctrl_ch == "k"
    cur = ui.filtered[ui.selected]
    if cur
      h = cur.host
      ui.mode = "form"
      ui.edit_idx = nil
      ui.form_idx = 1
      ui.form = {
        name: (h.name or h.host or "") .. " (Copy)"
        protocol: h.protocol or "sftp"
        host: h.host or ""
        port: tostring(h.port or 22)
        user: h.user or ""
        password: h.password or ""
        identity_file: h.identity_file or ""
      }
  elseif ctrl_ch == "d"
    cur = ui.filtered[ui.selected]
    if cur
      removed = table.remove ui.hosts, cur.idx
      save_hosts!
      apply_filter!
      ui.status_msg = "Removed '#{removed.name}'" if removed
  elseif key == "Backspace"
    if #ui.filter > 0
      ui.filter = ui.filter\sub(1, #ui.filter - 1)
      apply_filter!
  elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
    ui.filter ..= ev.text
    apply_filter!
  render_ui!

open_ui = ->
  load_hosts!
  ui.filter = ""
  ui.status_msg = ""
  ui.mode = "list"
  apply_filter!
  ui.open = true
  pyro.tui.open
    cols: ui.cols
    rows: ui.rows
    window: false
    on_key: on_key
    on_close: ->
      ui.open = false
  render_ui!

pyro.command "open", open_ui, "FTP / SFTP: Site Manager & Dual-Pane Client"

on_deactivate = ->
  if ui.open
    ui.open = false
    pyro.tui.close!

{ :on_deactivate, :pad_right }
