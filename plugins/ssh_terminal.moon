-- ssh_terminal.moon
-- SSH Destinations Manager, Quick Connect Sub-GUI, and Tabbed Terminal Wrapper.
-- All destinations, UI, and connection workflows live in this MoonScript plugin.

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

DEFAULT_HOSTS_MOON = [[-- pyro SSH Destinations
{
  { name: "Localhost SSH", host: "127.0.0.1", port: 22, user: "", identity_file: "", use_agent: true }
}
]]

state =
  open: false
  mode: "list" -- "list" | "quick" | "new" | "forwards"
  edit_idx: nil
  hosts: {}
  filtered: {}
  selected: 1
  scroll: 1
  filter: ""
  quick_input: ""
  -- ssh-09b: quick-connect forward-option scan switches (Ctrl+P / Ctrl+R
  -- in the quick input). OFF = the input parses exactly like ssh-08.
  parse_local: false
  parse_remote: false
  status_msg: ""
  form_idx: 1
  fwd_sel: 1
  form:
    name: ""
    host: ""
    port: "22"
    user: ""
    identity_file: ""
    use_agent: "yes"
  cols: 88
  rows: 26

hosts_file_path = ->
  pyro.fs.join pyro.fs.config_dir!, "ssh_hosts.moon"

-- ssh-05: pure auth/config layer (unit-tested from Rust via mlua; no pyro.*
-- calls here on purpose). Persistent auth is KEY FILE (-i) and SSH-AGENT —
-- both handled by ssh(1) itself. Passwords are NEVER persisted: loading a
-- legacy file scrubs any password field, serialization never writes one, and
-- PasswordAuthentication happens by typing into the terminal when ssh asks.
-- (Declared nil first so the methods below close over this LOCAL Auth —
-- moonscript would otherwise compile those references as global lookups.)
Auth = nil
Auth =
  quote: (s) ->
    escaped = (s or "")\gsub("\\", "\\\\")\gsub("\"", "\\\"")
    "\"#{escaped}\""

  -- parse_flag: only an explicit no-ish answer turns ssh-agent OFF;
  -- empty/missing/garbage keeps it ON (mirrors plain ssh(1) behaviour).
  parse_flag: (v) ->
    s = ((if v == nil then "" else tostring(v)))\gsub("^%s*(.-)%s*$", "%1")\lower!
    if s == "no" or s == "n" or s == "false" or s == "0" or s == "off" then false else true

  -- normalize_forwards: ssh-09a - keep a plain list of non-empty string
  -- -L specs from a loaded/manual entry; anything else is dropped noise.
  -- Validity is enforced at connect time (Rust refuses the whole dial and
  -- the message surfaces in the status line), so loading never fails here.
  normalize_forwards: (list) ->
    return nil unless type(list) == "table"
    out = {}
    for s in *list
      if s != nil and tostring(s) != ""
        table.insert out, tostring(s)
    if #out > 0 then out else nil

  -- split_specs: semicolon-separated forward specs (the form input) ->
  -- plain string list; empty/blank parts drop, nothing left -> nil.
  split_specs: (text) ->
    out = {}
    for part in tostring(text or "")\gmatch("[^;]+")
      s = part\gsub("^%s*(.-)%s*$", "%1")
      table.insert out, s if s != ""
    if #out > 0 then out else nil

  -- normalize: coerce one loaded/parsed entry to the canonical shape and DROP
  -- its password. Second return: true when a non-empty password was present
  -- (a legacy entry whose secret must be scrubbed from disk).
  normalize: (item) ->
    had_pw = item.password != nil and tostring(item.password) != ""
    {
      name: tostring(item.name or item.host or "")
      host: tostring(item.host or "")
      port: tonumber(item.port) or 22
      user: tostring(item.user or "")
      identity_file: tostring(item.identity_file or "")
      use_agent: Auth.parse_flag(item.use_agent)
      local_forwards: Auth.normalize_forwards(item.local_forwards)
      -- ssh-09b: per-site -R list + the saved on/off set (Forwards module).
      remote_forwards: Auth.normalize_forwards(item.remote_forwards)
      forwards_off: Auth.normalize_forwards(item.forwards_off)
    }, had_pw

  -- migrate: normalize a whole loaded list, dropping entries without a host.
  -- Returns (entries, scrubbed_password_count).
  migrate: (items) ->
    out = {}
    scrubbed = 0
    for item in *items
      if type(item) == "table" and item.host and tostring(item.host) != ""
        entry, had_pw = Auth.normalize(item)
        scrubbed += 1 if had_pw
        table.insert out, entry
    out, scrubbed

  -- notice: what the list pane shows after rewriting a legacy file (nil =
  -- nothing was scrubbed, keep the normal footer).
  notice: (count) ->
    return nil if not count or count <= 0
    word = if count == 1 then "password" else "passwords"
    "Scrubbed #{count} saved #{word} from ssh_hosts.moon - keys/ssh-agent persist; type a password when prompted."

  -- serialize: the exact file body. The password field simply does not
  -- exist any more, so a secret can never come back through a save.
  serialize: (hosts) ->
    lines = { "-- pyro SSH Destinations", "{" }
    for h in *hosts
      port_num = tonumber(h.port) or 22
      agent = if h.use_agent == false then "false" else "true"
      -- ssh-09a/09b: the three optional forward lists survive the file as
      -- quoted string lists; entries without them serialize EXACTLY as before.
      fw = ""
      for fp in *{ { "local_forwards", h.local_forwards }, { "remote_forwards", h.remote_forwards }, { "forwards_off", h.forwards_off } }
        lst = fp[2]
        if lst and #lst > 0
          quoted = [Auth.quote(s) for s in *lst]
          fw ..= ", #{fp[1]}: { " .. table.concat(quoted, ", ") .. " }"
      table.insert lines, "  { name: #{Auth.quote h.name}, host: #{Auth.quote h.host}, port: #{port_num}, user: #{Auth.quote h.user}, identity_file: #{Auth.quote h.identity_file}, use_agent: #{agent}#{fw} }"
    table.insert lines, "}"
    table.concat(lines, "\n") .. "\n"

  -- extra_args: ssh(1) args for the per-site agent toggle. use_agent ==
  -- false (strictly) -> IdentitiesOnly so ssh tries ONLY the -i key file.
  extra_args: (entry) ->
    if entry and entry.use_agent == false
      { "-o", "IdentitiesOnly=yes" }
    else
      {}

  -- summary: what this destination will try, for the details pane.
  summary: (entry) ->
    parts = {}
    if entry and entry.identity_file and entry.identity_file != ""
      table.insert parts, "key #{entry.identity_file}"
    if entry == nil or entry.use_agent != false
      table.insert parts, "ssh-agent"
    table.insert parts, "password (interactive)"
    table.concat parts, " + "

save_hosts = ->
  pyro.fs.write_text hosts_file_path!, Auth.serialize state.hosts

load_hosts = ->
  path = hosts_file_path!
  raw = pyro.fs.read_text path
  if not raw
    pyro.fs.write_text path, DEFAULT_HOSTS_MOON
    raw = DEFAULT_HOSTS_MOON
  fn, err = moon.loadstring raw, "@ssh_hosts.moon"
  if not fn
    state.status_msg = "Parse error in ssh_hosts.moon: #{tostring err}"
    state.hosts = {}
    return
  ok, res = pcall fn
  if ok and type(res) == "table"
    -- ssh-05: every load migrates through Auth (passwords scrubbed, agent
    -- flag normalized); a scrub rewrites the file so the secret is gone.
    state.hosts, scrubbed = Auth.migrate res
    if scrubbed > 0
      save_hosts!
      state.status_msg = Auth.notice scrubbed
  else
    state.status_msg = "Runtime error in ssh_hosts.moon: #{tostring res}" unless ok
    state.hosts = {}

pad_right = (s, width) ->
  return "" if width <= 0
  str = tostring(s or "")
  n = #str
  return str\sub(1, width) if n >= width
  str .. string.rep(" ", width - n)

apply_filter = ->
  state.filtered = {}
  q = state.filter\lower!
  for idx, h in ipairs state.hosts
    if q == "" or "#{h.name} #{h.user} #{h.host}:#{h.port}"\lower!\find(q, 1, true)
      table.insert state.filtered, { idx: idx, host: h }
  if #state.filtered == 0
    state.selected = 1
    state.scroll = 1
  else
    state.selected = #state.filtered if state.selected > #state.filtered
    state.selected = 1 if state.selected < 1

-- ssh-03: pure disconnect-detection / reconnect layer (unit-tested from Rust
-- via mlua). Notice text shown in the tab when the session drops, and which
-- keystroke reconnects a disconnected tab. No pyro.* calls here on purpose.
Disconnect =
  -- Banner written into the terminal when the SSH session closes. `reason`
  -- comes from the close event ("exited (exit status: 255)", "closed", ...);
  -- nil/empty renders as "eof". Wrapped in CRLF + yellow, ready to write.
  notice: (reason) ->
    r = if reason and reason ~= "" then reason else "eof"
    "\r\n\x1b[33m[pyro] SSH session closed (#{r}). Press [r] or [Enter] to reconnect.\x1b[0m\r\n"

  -- Keys that reconnect a dropped session: r, R, or Enter ("\r"). Any other
  -- byte (and nil) is a no-op while disconnected.
  reconnect_key: (bytes) ->
    bytes == "r" or bytes == "R" or bytes == "\r"

-- ssh-04b: pure trust-gate layer for the pre-dial host key check. The Rust
-- side probes the peer key (pyro.ssh.probe_host_key -> ssh-keyscan) and turns
-- it into a known_hosts decision (pyro.hostkey.verify, src/hostkey.rs); this
-- table is the decision TABLE the popup UI acts on, unit-tested from Rust via
-- mlua. No pyro.* calls here on purpose.
HostKeyGate =
  -- What the gate does for a probe result: connect straight away, ask once,
  -- refuse, or refuse because the probe itself failed (never dial blind).
  action: (probe_ok, decision) ->
    if not probe_ok then return "probe_failed"
    switch decision
      when "trusted" then "connect"
      when "unknown" then "ask"
      else "refuse"

  -- Why a connect was refused / aborted (shown in the terminal banner).
  fail_reason: (probe_ok, decision, err) ->
    if not probe_ok
      return "host key probe failed: #{tostring(err ~= "" and err or "unknown error")}"
    switch decision
      when "changed" then "host key CHANGED - possible man-in-the-middle"
      when "revoked" then "host key is REVOKED in known_hosts"
      when "no_plain_key" then "only cert-authority entries cover this host"
      else "host key not trusted (#{tostring decision})"

  -- First-connect answer: y/yes trust, anything else (Enter included) is No.
  answer_is_yes: (t) ->
    s = ((t or "")\gsub("^%s*(.-)%s*$", "%1"))\lower!
    s == "y" or s == "yes"

  -- Key-changed override: ONLY the full word yes (never a bare y), typed in
  -- full + Enter. Mirrors src/hostkey.rs override_answer.
  override_ok: (t) ->
    ((t or "")\gsub("^%s*(.-)%s*$", "%1"))\lower! == "yes"

-- (Declared nil first so the methods below close over this LOCAL Sessions
-- table — moonscript would otherwise compile those references as global
-- lookups, same trap as Auth above.)
Sessions = nil
-- ssh-06: pure multi-session layer backing the SSH tabs. One entry per open
-- SSH Workarea TUI, keyed by terminal id, so any number of sessions can be
-- open side by side AND the two ssh-06 popups (rename / close-confirm) can
-- find their tab's live state. Unit-tested from Rust via mlua; no pyro.*
-- calls in here on purpose.
Sessions =
  -- add: register one SSH tab. tid is filled with the Workarea TUI id as
  -- soon as pyro.tui.open returns it; the entry itself exists BEFORE that
  -- so callbacks created alongside it can close over one stable table.
  add: (list, tid, base_title) ->
    entry = { tid: tid, title: base_title, conn_id: nil, closed: false, disconnected: false, checking: false }
    table.insert list, entry
    entry

  find: (list, tid) ->
    for e in *list
      if e.tid == tid then return e
    nil

  remove: (list, tid) ->
    for i, e in ipairs list
      if e.tid == tid
        table.remove list, i
        return e
    nil

  -- live: does closing this tab right now destroy a session worth asking
  -- about? Connected OR still being established (host-key gate in flight)
  -- counts; a dead/dropped/never-started session does not - only a live
  -- session earns a close confirm.
  live: (entry) ->
    entry != nil and not entry.closed and (entry.conn_id != nil or entry.checking)

  -- rename: trim the typed name. Blank (or unknown tab) returns nil and the
  -- caller keeps the current title; otherwise the new title is applied to
  -- the entry and returned for pyro.term.set_title.
  rename: (list, tid, typed) ->
    entry = Sessions.find list, tid
    return nil unless entry
    s = tostring(typed or "")\gsub("^%s*(.-)%s*$", "%1")
    return nil if s == ""
    entry.title = s
    s

  -- confirm_text: the close-confirm popup body for a live session.
  confirm_text: (title) ->
    { "SSH session '#{tostring title}' is still connected.", "", "Closing the tab KILLS the remote session.", "Anything still running on the server keeps running; pyro just stops watching it." }

-- ssh-07: pure session-log layer for the SSH tabs. One timestamped log file
-- per SSH tab (created on the first F3-ON, reused for the tab's lifetime),
-- raw terminal bytes appended while enabled, and a notice that always names
-- the file. Unit-tested from Rust via mlua; no pyro.* calls here on purpose.
SessionLog = nil
SessionLog =
  -- file_name: `stamp` is the caller-supplied timestamp (tests pass a fixed
  -- one for determinism), `label` anything (tab title, user@host...). The
  -- result is safe on any filesystem: lowercase, only [a-z0-9._-], capped,
  -- never empty, and never a path (slashes become dashes, so "../evil"
  -- can't escape the log dir).
  file_name: (stamp, label) ->
    clean = tostring(label or "")\lower!\gsub("[^%w%._%-]", "-")
    clean = clean\gsub("%-+", "-")\gsub("^%-", "")\gsub("%-$", "")
    clean = "session" if clean == ""
    clean = clean\sub(1, 40)\gsub("%-$", "") if #clean > 40
    "ssh-#{stamp}-#{clean}.log"

  -- path_for: pure path join (keeps the module free of pyro.fs); tolerates
  -- a trailing slash on dir and an empty dir (name alone).
  path_for: (dir, name) ->
    d = tostring(dir or "")
    d = d\gsub("/+$", "") if #d > 1
    if d == "" then name else "#{d}/#{name}"

  -- header_text: the comment block at the top of a fresh log file — who,
  -- where, when. Raw terminal output follows verbatim below it.
  header_text: (label, target, stamp) ->
    "# pyro SSH session log\n# session: #{tostring(label or "")}\n# target: #{tostring(target or "")}\n# started: #{tostring(stamp or "")}\n"

  -- marker_text: a line appended INSIDE the file at every logging boundary
  -- ("started" / "resumed" / "paused"), so a reader can tell which chunks
  -- the log skipped.
  marker_text: (word, stamp) ->
    "-- logging #{tostring(word)} #{tostring(stamp)} --\r\n"

  -- notice_text: the line echoed into the tab on every toggle. The log
  -- path is shown, never hidden — "where is my session log" must never
  -- require reading the source.
  notice_text: (on, path) ->
    if on
      "[pyro] Session log ON -> #{tostring(path)} (F3 pauses)"
    else
      "[pyro] Session log paused - #{tostring(path)} kept (F3 resumes)"

-- ssh-09b: pure per-site forwards layer. A destination saves its -L and -R
-- specs (local_forwards / remote_forwards) plus a forwards_off set of
-- "<flag> <spec>" keys; a connect only carries the ON ones - switched-off
-- forwards stay saved and can be flipped back on (Ctrl+F in the list).
-- Keys match the saved spelling EXACTLY (the destinations file is the
-- source of truth; Rust canonicalizes at dial time). Unit-tested from Rust
-- via mlua; no pyro.* calls here on purpose.
Forwards = nil
Forwards =
  -- key: identity of one saved forward ("L 8080:db:3306" / "R 2080:api:80").
  key: (flag, spec) ->
    "#{flag} #{spec}"

  -- is_off: is this key in the saved off set?
  is_off: (entry, key) ->
    for k in *(entry.forwards_off or {})
      if k == key then return true
    false

  -- rows: merged view in list order (-L list, then -R list):
  -- { flag, spec, key, on }.
  rows: (entry) ->
    out = {}
    for s in *(entry.local_forwards or {})
      table.insert out, { flag: "L", spec: s, key: Forwards.key("L", s) }
    for s in *(entry.remote_forwards or {})
      table.insert out, { flag: "R", spec: s, key: Forwards.key("R", s) }
    for r in *out
      r.on = not Forwards.is_off(entry, r.key)
    out

  -- toggle: flip one saved forward. Returns the NEW state (true = on);
  -- nil for a key this destination does not carry (nothing is touched).
  toggle: (entry, key) ->
    known = false
    for r in *Forwards.rows entry
      if r.key == key then known = true
    return nil unless known
    entry.forwards_off or= {}
    for i, k in ipairs entry.forwards_off
      if k == key
        table.remove entry.forwards_off, i
        return true
    table.insert entry.forwards_off, key
    false

  -- enabled_lists: what pyro.ssh.connect gets for this site, as
  -- (locals, remotes); empty lists are nil (ssh-09a's connect contract).
  enabled_lists: (entry) ->
    loc, rem = {}, {}
    for r in *Forwards.rows entry
      if r.on
        if r.flag == "L" then table.insert loc, r.spec else table.insert rem, r.spec
    loc = if #loc > 0 then loc else nil
    rem = if #rem > 0 then rem else nil
    loc, rem

  -- summary: the details-pane line ("2 on, 1 off"); nil = no forwards.
  summary: (entry) ->
    on, off = 0, 0
    for r in *Forwards.rows entry
      if r.on then on += 1 else off += 1
    return nil if on + off == 0
    return "#{on} on" if off == 0
    return "#{off} off" if on == 0
    "#{on} on, #{off} off"

-- ssh-10 cross-open: this plugin's half of the path-handoff contract with
-- the ftp_sftp plugin (unit-tested from Rust via mlua; the pure parts make no
-- pyro.* calls). SFTP pane -> here: connect_host with cd_dir, dialed with a
-- quoted cd after the login shell settles. Here -> SFTP: F4 probes the live
-- shell with pwd and ships the answer over the bus / mailbox (see Handoff
-- in ftp_sftp.moon for the shared contract).
Handoff = {}

-- printable host-ish string: no spaces, no control chars, length-capped.
Handoff.valid_host = (h) ->
  return false unless type(h) == "string" and h != "" and #h <= 255
  for i = 1, #h
    b = h\byte(i)
    return false if b < 33 or b > 126
  true

-- absolute remote path with no control characters (CR/LF could inject
-- keystrokes into the login shell, so they are refused outright).
Handoff.valid_dir = (d) ->
  return false unless type(d) == "string" and d\sub(1, 1) == "/"
  return false if #d > 4096
  for i = 1, #d
    b = d\byte(i)
    return false if b < 32 or b == 127
  true

-- port: digits in, integer out; anything else is nil (caller defaults).
Handoff.clean_port = (p) ->
  n = tonumber(p)
  return nil unless n
  n = math.floor(n)
  return n if n >= 1 and n <= 65535
  nil

-- Shell-quoted cd for the fresh login shell: single-quotes around it with
-- the '\'' escape, so spaces, tabs and quotes in the path survive untouched
-- and nothing else can slip through (valid_dir already banned control chars).
Handoff.cd_command = (dir) ->
  return nil unless Handoff.valid_dir dir
  "cd '" .. (dir\gsub("'", "'\\''")) .. "'\r\n"

-- Best-effort parser for the pwd probe reply. After writing "pwd\r" the
-- remote echoes the command inside its prompt line; the genuine reply sits
-- ALONE on its own line: starts with '/', printable-only, no spaces (a path
-- that breaks this rule is beyond best-effort - the timeout says so). nil
-- keeps probing; a clean line wins the moment it scrolls in.
Handoff.scan_pwd = (buf) ->
  return nil unless type(buf) == "string" and buf != ""
  for line in (buf .. "\n")\gmatch "([^\r\n]*)[\r\n]"
    if line\sub(1, 1) == "/" and line != "/"
      clean = true
      for i = 1, #line
        b = line\byte(i)
        if b < 33 or b == 127
          clean = false
          break
      return line if clean
  nil

-- SFTP payload -> an entry connect_host accepts. Odd dirs degrade to "no cd"
-- rather than refusing the whole connect; the host is the one hard part.
Handoff.ssh_entry = (payload) ->
  return nil, "no handoff payload" unless type(payload) == "table"
  return nil, "handoff needs a host" unless Handoff.valid_host payload.host
  {
    name: if payload.name and payload.name != "" then tostring(payload.name) else payload.host
    host: payload.host
    port: Handoff.clean_port(payload.port) or 22
    user: tostring(payload.user or "")
    identity_file: tostring(payload.identity_file or "")
    cd_dir: if Handoff.valid_dir(payload.dir) then payload.dir else ""
  }

-- Deliver a handoff: straight over the bus when the other plugin listens,
-- else into the shared mailbox (latest payload per topic wins). Returns
-- "sent" | "queued".
Handoff.publish = (topic, payload) ->
  hooks = pyro._hooks
  if hooks and hooks[topic] and #hooks[topic] > 0
    pyro.emit topic, payload
    return "sent"
  pyro._handoff or= {}
  pyro._handoff[topic] = payload
  "queued"

-- Take a queued handoff exactly once (nil when nothing waits).
Handoff.take = (mailbox, topic) ->
  return nil unless mailbox
  p = mailbox[topic]
  mailbox[topic] = nil
  p

-- ssh-04b wiring: probe -> verify -> (Popup TUI prompt when Unknown, hard
-- refuse on Changed/Revoked) -> dial. Prompts serialize through `waiting` so
-- two tabs connecting at once never fight over the one Popup TUI slot.
HostKeyPrompt =
  active: false
  waiting: {}

  run: (entry, done) ->
    table.insert HostKeyPrompt.waiting, { entry: entry, done: done }
    HostKeyPrompt.pump!

  pump: ->
    if HostKeyPrompt.active or #HostKeyPrompt.waiting == 0 then return
    HostKeyPrompt.active = true
    HostKeyPrompt.step table.remove(HostKeyPrompt.waiting, 1)

  -- One 78x16 frame for both prompts: box, up to 11 body lines, footer hint.
  paint: (title, lines, fg, bg, footer) ->
    pyro.tui.clear fg, bg
    pyro.tui.box 0, 0, 78, 16, title, C.YELLOW, bg, true
    for i = 1, math.min(#lines, 11)
      pyro.tui.print 2, 2 + i, (" " .. tostring(lines[i]))\sub(1, 76), fg, bg
    if footer
      pyro.tui.print 2, 14, tostring(footer)\sub(1, 76), C.YELLOW, bg

  -- Probe first (never dial blind), then verify, then act on the decision:
  -- trusted -> dial; unknown -> one-question Popup TUI; changed/revoked ->
  -- red Popup TUI that only "yes" + Enter overrides once.
  step: (job) ->
    host = job.entry.host
    port = tonumber(job.entry.port) or 22
    finish = (ok, reason) ->
      HostKeyPrompt.active = false
      job.done(ok, reason)
      HostKeyPrompt.pump!
    pyro.ssh.probe_host_key
      host: host
      port: port
      on_result: (id, ok, info) ->
        unless ok
          finish false, HostKeyGate.fail_reason(false, nil, info and info.error or "")
          return
        decision, vinfo = pyro.hostkey.verify
          host: host
          port: port
          key_type: info.key_type
          key_b64: info.key_b64
        act = HostKeyGate.action(true, decision)
        if act == "connect"
          finish true
        elseif act == "ask"
          HostKeyPrompt.show_trust host, port, info, vinfo, finish
        elseif act == "refuse"
          HostKeyPrompt.show_warning host, port, decision, vinfo, finish
        else -- "probe_failed" (can only come from !ok, guarded above)
          finish false, HostKeyGate.fail_reason(false, nil, "")

  show_trust: (host, port, probe, vinfo, finish) ->
    -- ssh-04a first-connect prompt: [y/N], Enter is No.
    title = " SSH Host Key "
    lines = { "First connection to #{host}:#{port} - this key is new.", "" }
    for l in (vinfo.text or "")\gmatch("[^\r\n]+")
      table.insert lines, l
    footer = "  [y] Trust and connect    [N] / [Esc] Cancel "
    on_key = (ev) ->
      if ev.key == "Escape" or ev.text == "n" or ev.text == "N"
        pyro.tui.close!
        finish false, "host key not accepted"
      elseif ev.text == "y" or ev.text == "Y"
        ok_acc, err = pyro.hostkey.accept
          host: host
          port: port
          key_type: probe.key_type
          key_b64: probe.key_b64
        pyro.tui.close!
        if ok_acc
          finish true -- remembered in known_hosts for next time
        else
          finish false, "could not save known_hosts: #{tostring err}"
    pyro.tui.open
      kind: "popup"
      -- m2-05: F1 in this popup shows the host-key prompt's keys.
      context: "popup.ssh_terminal.hostkey"
      cols: 78
      rows: 16
      title: title
      window: false
      on_key: on_key
    HostKeyPrompt.paint title, lines, C.LGRAY, C.BLUE, footer

  show_warning: (host, port, decision, vinfo, finish) ->
    -- ssh-04a changed-key prompt: refuses by default; only the full word
    -- "yes" + Enter overrides, and the override is NOT remembered.
    title = " !! HOST KEY MISMATCH !! "
    lines = {}
    for l in (vinfo.text or "")\gmatch("[^\r\n]+")
      table.insert lines, l
    typed = ""
    draw = ->
      HostKeyPrompt.paint title, lines, C.WHITE, C.RED,
        " Type yes + Enter to connect ONCE | [Esc] refuse | typed: #{typed}_ "
    on_key = (ev) ->
      if ev.key == "Escape" or ev.text == "n" or ev.text == "N"
        pyro.tui.close!
        finish false, "#{HostKeyGate.fail_reason(true, decision)} (refused)"
      elseif ev.key == "Backspace"
        typed = typed\sub(1, #typed - 1) if #typed > 0
        draw!
      elseif ev.key == "Enter"
        pyro.tui.close!
        if HostKeyGate.override_ok(typed)
          finish true -- once, and NOT written to known_hosts
        else
          finish false, "#{HostKeyGate.fail_reason(true, decision)} (refused)"
      elseif ev.text and #ev.text == 1 and not ev.ctrl and not ev.alt and ev.text >= " "
        typed ..= ev.text
        draw!
    pyro.tui.open
      kind: "popup"
      context: "popup.ssh_terminal.hostkey"
      cols: 78
      rows: 16
      title: title
      window: false
      on_key: on_key
    draw!


-- ssh-06: the live SSH tab registry. Every SSH Workarea TUI adds one entry
-- at connect and drops it on close; the rename/close prompts look sessions
-- up by terminal id, so any number of SSH tabs coexist.
Sessions.list = {}

-- ssh-06 rename tab: F2 in an SSH terminal opens this Popup TUI; Enter
-- applies the typed name via pyro.term.set_title, blank/Esc keeps it.
RenamePrompt =
  open: (sess) ->
    title = " Rename SSH Tab "
    typed = ""
    draw = ->
      pyro.tui.clear C.LGRAY, C.BLUE
      pyro.tui.box 0, 0, 78, 12, title, C.YELLOW, C.BLUE, true
      pyro.tui.print 2, 3, pad_right("Current name: #{tostring sess.title}", 76), C.LGRAY, C.BLUE
      pyro.tui.print 2, 5, "New name (blank keeps the current one):", C.WHITE, C.BLUE
      pyro.tui.print 2, 7, pad_right("> #{typed}_", 74), C.YELLOW, C.CYAN
      pyro.tui.print 2, 9, "  [Enter] Apply    [Esc] Cancel  ", C.LCYAN, C.BLUE
    on_key = (ev) ->
      if ev.key == "Escape"
        pyro.tui.close!
      elseif ev.key == "Enter"
        pyro.tui.close!
        tid = sess.tid
        applied = Sessions.rename Sessions.list, tid, typed
        if applied
          pyro.term.set_title tid, applied
      elseif ev.key == "Backspace"
        typed = typed\sub(1, #typed - 1) if #typed > 0
        draw!
      elseif ev.text and #ev.text == 1 and not ev.ctrl and not ev.alt and ev.text >= " "
        typed ..= ev.text
        draw!
    pyro.tui.open
      kind: "popup"
      context: "popup.ssh_terminal.rename"
      cols: 78
      rows: 12
      title: title
      window: false
      on_key: on_key
    draw!

-- ssh-06 close confirm: asked before an SSH tab with a LIVE session closes
-- (the app defers via on_close_request). Yes kills the session and closes
-- the tab itself - pyro.term.close does NOT re-fire on_close, so the cleanup
-- that on_close would have done happens here first.
ClosePrompt =
  open: (sess) ->
    title = " Close SSH Tab? "
    draw = ->
      pyro.tui.clear C.LGRAY, C.BLUE
      pyro.tui.box 0, 0, 78, 12, title, C.YELLOW, C.BLUE, true
      lines = Sessions.confirm_text sess.title
      for i = 1, math.min(#lines, 6)
        pyro.tui.print 2, 2 + i, (" " .. tostring(lines[i]))\sub(1, 76), C.LGRAY, C.BLUE
      pyro.tui.print 2, 9, "  [Y / Enter] Close anyway    [N] / [Esc] Keep open  ", C.YELLOW, C.BLUE
    on_key = (ev) ->
      if ev.key == "Enter" or ev.text == "y" or ev.text == "Y"
        pyro.tui.close!
        tid = sess.tid
        sess.closed = true
        conn_id = sess.conn_id
        if conn_id
          pyro.ssh.close conn_id
          sess.conn_id = nil
        Sessions.remove Sessions.list, tid
        pyro.term.close tid
      elseif ev.key == "Escape" or ev.text == "n" or ev.text == "N"
        pyro.tui.close!
    pyro.tui.open
      kind: "popup"
      context: "popup.ssh_terminal.tabclose"
      cols: 78
      rows: 12
      title: title
      window: false
      on_key: on_key
    draw!

connect_host = (entry) ->
  return unless entry and entry.host and entry.host ~= ""
  label = if entry.name and entry.name ~= ""
    entry.name
  elseif entry.user and entry.user ~= ""
    "#{entry.user}@#{entry.host}"
  else
    entry.host

  base_title = "ssh: #{label}"
  -- ssh-06: all per-tab state lives in one Sessions entry (not closure
  -- locals) so the rename / close-confirm popups reach it by terminal id
  -- and N SSH tabs coexist. tid lands once pyro.tui.open returns.
  sess = Sessions.add Sessions.list, 0, base_title

  write_term = (s) ->
    pyro.term.write sess.tid, s unless sess.closed

  start_ssh = ->
    sess.disconnected = false
    -- ssh-05: auth is key file (-i) + ssh-agent (inherited SSH_AUTH_SOCK),
    -- with the per-site agent toggle wired through extra_args. NO password
    -- auto-typing: if the server falls back to password auth, ssh(1) prints
    -- its own prompt into the terminal and the user types it live (the PTY
    -- echoes nothing; pyro never sees or stores the secret).
    -- ssh-09b: the per-site on/off set (forwards_off) filters what the dial
    -- actually carries; switched-off forwards stay saved in the file.
    loc_fw, rem_fw = Forwards.enabled_lists entry
    cid, err = pyro.ssh.connect
      host: entry.host
      port: tonumber(entry.port) or 22
      user: if entry.user and entry.user ~= "" then entry.user else nil
      identity_file: if entry.identity_file and entry.identity_file ~= "" then entry.identity_file else nil
      extra_args: Auth.extra_args entry
      -- ssh-09a: optional per-site local_forwards = { "8080:db:3306", ... }
      -- (plain list of -L specs); ssh-09b adds remote_forwards (-R). Rust
      -- validates both lists BEFORE dialing; one bad spec refuses the
      -- connect with a status message.
      local_forwards: loc_fw
      remote_forwards: rem_fw
      cols: 100
      rows: 30
      on_connect: (id) ->
        write_term "\x1b[90m[pyro] Connecting to #{entry.host}:#{entry.port or 22}...\x1b[0m\r\n"
      on_data: (id, bytes) ->
        -- ssh-07: the log mirrors raw terminal output while enabled.
        pyro.fs.append_text(sess.log_path, bytes) if sess.log_on
        -- ssh-10: the F4 pwd probe siphons its answer out of the raw stream
        -- (everything still lands in the tab untouched; capture only scans).
        if sess.pwd_pending and not sess.pwd_done
          sess.pwd_buf = (sess.pwd_buf or "") .. (bytes or "")
          found = Handoff.scan_pwd sess.pwd_buf
          if found
            sess.pwd_done = true
            sess.pwd_pending = false
            note = Handoff.publish "pyro.open_sftp_here", {
              host: entry.host
              port: tonumber(entry.port) or 22
              user: entry.user or ""
              identity_file: entry.identity_file or ""
              name: entry.name or entry.host
              dir: found
            }
            extra = if note == "sent" then "..." else " (SFTP tab opens it on start)..."
            write_term "\x1b[90m[pyro] Opening SFTP at #{found}#{extra}\x1b[0m\r\n"
          elseif #sess.pwd_buf > 8192
            sess.pwd_pending = false
            write_term "\x1b[33m[pyro] No readable pwd reply - SFTP handoff cancelled.\x1b[0m\r\n"
        pyro.term.write sess.tid, bytes
      on_close: (id, reason) ->
        sess.conn_id = nil
        sess.disconnected = true
        notice = Disconnect.notice(reason)
        pyro.fs.append_text(sess.log_path, notice) if sess.log_on
        write_term notice

    if not cid
      sess.disconnected = true
      write_term "\x1b[31m[pyro] Failed to start SSH: #{tostring err}\x1b[0m\r\n"
    else
      sess.conn_id = cid
      -- ssh-10: cross-open from SFTP: have the login shell cd into the folder
      -- the SFTP pane was looking at. A short settle delay lets the shell
      -- print its first prompt before the cd reaches it (best effort).
      if entry.cd_dir and entry.cd_dir != ""
        cd_cmd = Handoff.cd_command entry.cd_dir
        if cd_cmd
          pyro.timer.after 400, ->
            if not sess.closed and sess.conn_id
              pyro.ssh.send sess.conn_id, cd_cmd

  -- ssh-07: F3 toggles this tab's session log. One timestamped file per
  -- tab under <config>/ssh-logs/, created on the first ON and reused for
  -- the tab's lifetime (pause/resume append markers); the path is always
  -- echoed into the tab so it is never a secret.
  toggle_log = (s) ->
    return unless s and not s.closed
    first = s.log_path == nil
    if first
      stamp = os.date "%Y%m%d-%H%M%S"
      s.log_path = SessionLog.path_for(
        pyro.fs.join(pyro.fs.config_dir!, "ssh-logs"),
        SessionLog.file_name(stamp, s.title)
      )
      s.log_on = true
      pyro.fs.append_text s.log_path,
        SessionLog.header_text(s.title, "#{entry.host}:#{entry.port or 22}", stamp)
    else
      s.log_on = not s.log_on
    word = if first then "started" elseif s.log_on then "resumed" else "paused"
    pyro.fs.append_text s.log_path, SessionLog.marker_text(word, os.date("%H:%M:%S"))
    write_term "\x1b[90m#{SessionLog.notice_text(s.log_on, s.log_path)}\x1b[0m\r\n"

  -- ssh-04b: probe + known_hosts decision runs BEFORE every dial (first
  -- connect and [r]-reconnect alike). Only a gate pass reaches start_ssh.
  check_and_connect = ->
    return if not sess or sess.closed or sess.checking
    sess.checking = true
    sess.disconnected = false
    write_term "\x1b[90m[pyro] Checking host key for #{entry.host}:#{entry.port or 22}...\x1b[0m\r\n"
    HostKeyPrompt.run entry, (ok, reason) ->
      sess.checking = false
      return if sess.closed
      if ok
        start_ssh!
      else
        sess.disconnected = true
        write_term "\r\n\x1b[31m[pyro] SSH not started: #{reason}\x1b[0m\r\n\x1b[33m[pyro] Press [r] or [Enter] to retry (host key check + connect).\x1b[0m\r\n"

  sess.tid = pyro.tui.open
    -- m2-07: explicit TUI kind — Workarea TUI (fills this tab, on_resize).
    kind: "workarea"
    title: base_title
    -- m2-05: F1 in this tab shows the audit table's SSH Terminal rows.
    context: "workarea.ssh_terminal"
    cols: 100
    rows: 30
    on_input: (tid, bytes) ->
      sess = Sessions.find Sessions.list, tid
      return unless sess
      conn_id = sess.conn_id
      disconnected = sess.disconnected
      -- ssh-06: F2 renames THIS tab; every other keystroke keeps its old
      -- meaning (send to the remote, or [r] reconnect after a drop).
      if bytes == "\x1bOQ"
        RenamePrompt.open sess
      elseif bytes == "\x1bOR"
        toggle_log sess
      elseif bytes == "\x1bOS"
        -- ssh-10: F4 opens an SFTP Dual-Pane tab at this terminal's current
        -- folder, found best-effort by asking the live remote shell for pwd.
        if conn_id and not sess.pwd_pending
          sess.pwd_pending = true
          sess.pwd_done = false
          sess.pwd_buf = ""
          write_term "\x1b[90m[pyro] Asking the remote shell for its folder...\x1b[0m\r\n"
          pyro.ssh.send conn_id, "pwd\r"
          pyro.timer.after 5000, ->
            if sess.pwd_pending and not sess.pwd_done
              sess.pwd_pending = false
              write_term "\x1b[33m[pyro] No pwd reply in time - SFTP handoff cancelled.\x1b[0m\r\n"
      elseif conn_id
        pyro.ssh.send conn_id, bytes
      elseif disconnected and Disconnect.reconnect_key(bytes)
        check_and_connect!
    on_resize: (tid, cols, rows) ->
      s = Sessions.find Sessions.list, tid
      conn_id = s and s.conn_id
      pyro.ssh.resize(conn_id, cols, rows) if conn_id
    -- ssh-06: Ctrl+W / tab × routes here FIRST while a session is live; the
    -- popup then either closes the tab itself or leaves it open. A dropped
    -- or dead session closes silently.
    on_close_request: (tid) ->
      s = Sessions.find Sessions.list, tid
      if s and Sessions.live s
        ClosePrompt.open s
        return true
      Sessions.remove Sessions.list, tid
      false
    on_close: (tid) ->
      sess.closed = true
      conn_id = sess.conn_id
      if conn_id
        pyro.ssh.close conn_id
        sess.conn_id = nil
      Sessions.remove Sessions.list, tid

  check_and_connect!

-- ssh-09b Quick grammar: [user@]host[:port] plus any number of -L/-R forward
-- options ("-L 8080:db:3306" or the glued "-R9000:0.0.0.0:3000" form). An
-- option's flag is only honoured while its Ctrl+P / Ctrl+R scan switch is ON;
-- with both off the raw string parses EXACTLY like it always did. The specs
-- ride the entry (local_forwards / remote_forwards) and are validated by
-- Rust at connect time - parse-once-reject-all.
parse_quick_target = (raw) ->
  s = raw\match "^%s*(.-)%s*$"
  return nil if not s or s == ""
  locals, remotes = {}, {}
  if state.parse_local or state.parse_remote
    words = [w for w in s\gmatch("%S+")]
    target_words = {}
    i = 1
    while i <= #words
      w = words[i]
      flag, inline = nil, ""
      if #w >= 2 and w\sub(1, 2) == "-L" and state.parse_local
        flag, inline = "L", w\sub(3)
      elseif #w >= 2 and w\sub(1, 2) == "-R" and state.parse_remote
        flag, inline = "R", w\sub(3)
      if flag
        spec = if inline != "" then inline else words[i + 1]
        return nil unless spec and spec != ""   -- option without spec: refuse
        i += 1 unless inline != ""
        table.insert(if flag == "L" then locals else remotes, spec)
      else
        table.insert target_words, w
      i += 1
    -- the TARGET is one word; if options were mixed with several bare words
    -- the target is ambiguous - refuse instead of guessing.
    return nil if #target_words != 1
    s = target_words[1]
  user = ""
  rest = s
  at_pos = s\find "@", 1, true
  if at_pos
    user = s\sub 1, at_pos - 1
    rest = s\sub at_pos + 1
  host = rest
  port = 22
  colon_pos = rest\find ":", 1, true
  if colon_pos
    host = rest\sub 1, colon_pos - 1
    port = tonumber(rest\sub(colon_pos + 1)) or 22
  return nil if host == ""
  entry = { name: s, host: host, port: port, user: user, identity_file: "" }
  entry.local_forwards = if #locals > 0 then locals else nil
  entry.remote_forwards = if #remotes > 0 then remotes else nil
  entry

render = ->
  return unless state.open
  cols, rows = state.cols, state.rows
  list_w = math.floor cols * 0.58
  info_x = list_w + 1
  info_w = cols - info_x - 1

  title = switch state.mode
    when "quick" then " SSH Quick Connect "
    when "new" then " Add SSH Destination "
    when "forwards" then " SSH Saved Forwards "
    else " SSH Destinations (Ctrl+Alt+T) "

  pyro.tui.clear C.LGRAY, C.BLUE
  pyro.tui.box 0, 0, cols, rows, title, C.LCYAN, C.BLUE, true

  if state.mode == "list"
    pyro.tui.vline list_w, 2, rows - 5, C.LCYAN, false
    pyro.tui.print 2, 1, "Filter: #{pad_right(state.filter .. '_', list_w - 11)}", C.LCYAN, C.BLUE
    pyro.tui.print info_x + 1, 1, "Destination Details", C.YELLOW, C.BLUE
    pyro.tui.hline 1, 2, cols - 2, C.LCYAN, false

    list_rows = rows - 6
    if state.selected < state.scroll
      state.scroll = state.selected
    elseif state.selected >= state.scroll + list_rows
      state.scroll = state.selected - list_rows + 1

    for i = 0, list_rows - 1
      idx = state.scroll + i
      y = 3 + i
      item = state.filtered[idx]
      if item
        h = item.host
        is_sel = idx == state.selected
        fg = if is_sel then C.WHITE else C.LGRAY
        bg = if is_sel then C.CYAN else C.BLUE
        marker = if is_sel then "> " else "  "
        target = if h.user ~= "" then "#{h.user}@#{h.host}" else h.host
        line = "#{marker}#{pad_right(h.name, 20)} #{target}"
        -- ssh-09b: sites that carry saved forwards show the on/off tally.
        if fw_sum = Forwards.summary h
          line ..= "  [fw #{fw_sum}]"
        pyro.tui.print 2, y, pad_right(line, list_w - 3), fg, bg

    cur = state.filtered[state.selected]
    if cur
      h = cur.host
      pyro.tui.print info_x + 1, 4, "Name: #{pad_right(h.name, info_w - 8)}", C.WHITE, C.BLUE
      pyro.tui.print info_x + 1, 5, "Host: #{pad_right(h.host, info_w - 8)}", C.LCYAN, C.BLUE
      pyro.tui.print info_x + 1, 6, "Port: #{h.port}", C.LGRAY, C.BLUE
      pyro.tui.print info_x + 1, 7, "User: #{pad_right(h.user ~= '' and h.user or '(default)', info_w - 8)}", C.LGRAY, C.BLUE
      pyro.tui.print info_x + 1, 8, "Auth: #{pad_right(Auth.summary(h), info_w - 8)}", C.LGRAY, C.BLUE
      key_disp = if h.identity_file ~= "" then h.identity_file else "(default)"
      pyro.tui.print info_x + 1, 9, "Key : #{pad_right(key_disp, info_w - 8)}", C.LGRAY, C.BLUE
      -- ssh-09b: saved forwards line (nil = this site carries none).
      if fw_sum = Forwards.summary h
        pyro.tui.print info_x + 1, 10, "Fwrs: #{pad_right(fw_sum, info_w - 8)}", C.LGRAY, C.BLUE
    else
      pyro.tui.print info_x + 1, 4, "No destinations match.", C.DGRAY, C.BLUE

    pyro.tui.print info_x + 1, 11, "Shortcuts:", C.YELLOW, C.BLUE
    pyro.tui.print info_x + 1, 12, "[Enter]  Connect in Tab", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 13, "[Ctrl+Q] Quick Connect", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 14, "[Ctrl+N] New Host", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 15, "[Ctrl+E] Edit Host", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 16, "[Ctrl+K] Clone Host", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 17, "[Ctrl+D] Delete Host", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 18, "[Ctrl+F] Forwards on/off", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 19, "[Esc]    Close", C.LGRAY, C.BLUE

  elseif state.mode == "quick"
    pyro.tui.print 4, 4, "Enter target (user@host or user@host:port):", C.WHITE, C.BLUE
    pyro.tui.print 4, 6, "> #{pad_right(state.quick_input .. '_', cols - 10)}", C.YELLOW, C.CYAN
    pyro.tui.print 4, 9, "[Enter] Connect   [Esc] Back to List", C.LCYAN, C.BLUE
    -- ssh-09b: the -L/-R option scan switches + a live tally of what the
    -- current input would forward. OFF = plain ssh-08 parsing.
    pfw = parse_quick_target state.quick_input
    n_l = if pfw and pfw.local_forwards then #pfw.local_forwards else 0
    n_r = if pfw and pfw.remote_forwards then #pfw.remote_forwards else 0
    l_on = if state.parse_local then "ON " else "off"
    r_on = if state.parse_remote then "ON " else "off"
    pyro.tui.print 4, 11, "Opts: [Ctrl+P] -L #{l_on}  [Ctrl+R] -R #{r_on}   parsed: -L #{n_l} -R #{n_r}", C.LGRAY, C.BLUE
    pyro.tui.print 4, 12, "e.g. bc@db:2222 -L 8080:localhost:80 -R 9000:0.0.0.0:3000", C.DGRAY, C.BLUE

  elseif state.mode == "forwards"
    -- ssh-09b: per-site forward manager. Enter/Space flips one saved -L/-R
    -- entry; the flip saves immediately (the next connect obeys it).
    cur = state.filtered[state.selected]
    h = cur and cur.host
    rows_f = if h then Forwards.rows h else {}
    state.fwd_sel = math.min(state.fwd_sel, math.max(1, #rows_f))
    pyro.tui.print 4, 3, "Saved forwards for #{h and h.name or '(none)'}:", C.WHITE, C.BLUE
    pyro.tui.print 4, 4, "[Enter/Space] toggle on/off   [Esc] back", C.YELLOW, C.BLUE
    for i, r in ipairs rows_f
      y = 6 + (i - 1)
      is_sel = i == state.fwd_sel
      fg = if not r.on then C.DGRAY elseif is_sel then C.WHITE else C.LGREEN
      bg = if is_sel then C.CYAN else C.BLUE
      marker = if is_sel then "> " else "  "
      state_w = if r.on then "[on ]" else "[off]"
      line = "#{marker}#{state_w} -#{r.flag} #{r.spec}"
      pyro.tui.print 4, y, pad_right(line, cols - 10), fg, bg
    if #rows_f == 0
      pyro.tui.print 4, 6, "(this destination carries no saved forwards)", C.DGRAY, C.BLUE

  elseif state.mode == "new"
    fields = {
      { key: "name", label: "Profile Name  ", secret: false }
      { key: "host", label: "Host / IP     ", secret: false }
      { key: "port", label: "Port (22)     ", secret: false }
      { key: "user", label: "Username      ", secret: false }
      { key: "identity_file", label: "Key File Path ", secret: false }
      -- ssh-05: no password field. Key file + ssh-agent persist; if the
      -- server only does passwords, ssh asks live in the terminal tab.
      { key: "use_agent", label: "Ssh-Agent    ", secret: false }
      -- ssh-09b: per-site saved forwards, semicolon-separated -L / -R specs
      -- ("8080:db:3306; 9000:0.0.0.0:3000"). On/off flips live in Ctrl+F.
      { key: "local_forwards", label: "Loc Fwds -L ", secret: false }
      { key: "remote_forwards", label: "Rem Fwds -R ", secret: false }
    }
    pyro.tui.print 4, 3, "Fill destination fields (Tab/Up/Down to move, Enter to save):", C.WHITE, C.BLUE
    for i, f in ipairs fields
      raw_val = state.form[f.key] or ""
      disp_val = if f.secret then string.rep("*", #raw_val) else raw_val
      active = i == state.form_idx
      fg = if active then C.YELLOW else C.LGRAY
      bg = if active then C.CYAN else C.BLUE
      suffix = if active then "_" else ""
      pyro.tui.print 4, 5 + (i - 1) * 2, "#{f.label}: #{pad_right(disp_val .. suffix, cols - 24)}", fg, bg
    pyro.tui.print 4, 18, "[Tab/Down] Next Field   [Enter] Save Destination   [Esc] Cancel", C.LCYAN, C.BLUE

  pyro.tui.hline 1, rows - 3, cols - 2, C.LCYAN, false
  msg = if state.status_msg ~= "" then state.status_msg else "Config: #{hosts_file_path!}"
  pyro.tui.print 2, rows - 2, pad_right(msg, cols - 4), C.YELLOW, C.BLUE

close_ui = ->
  state.open = false
  pyro.tui.close!

on_key = (ev) ->
  return unless state.open
  key = ev.key

  if state.mode == "quick"
    if key == "Escape"
      state.mode = "list"
    elseif ev.ctrl and ev.text and ev.text\lower! == "p"
      -- ssh-09b: -L option scan toggle (see parse_quick_target).
      state.parse_local = not state.parse_local
    elseif ev.ctrl and ev.text and ev.text\lower! == "r"
      state.parse_remote = not state.parse_remote
    elseif key == "Enter"
      entry = parse_quick_target state.quick_input
      if entry
        close_ui!
        connect_host entry
        return
      else
        state.status_msg = "Invalid target. Use user@host[:port]"
    elseif key == "Backspace"
      state.quick_input = state.quick_input\sub(1, #state.quick_input - 1) if #state.quick_input > 0
    elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
      state.quick_input ..= ev.text
    render!
    return

  if state.mode == "forwards"
    -- ssh-09b: the per-site manager. A flip takes effect immediately (and is
    -- written to disk right away) - the next connect of this site obeys it.
    cur = state.filtered[state.selected]
    h = cur and cur.host
    if key == "Escape"
      state.mode = "list"
    elseif key == "Up"
      state.fwd_sel -= 1 if state.fwd_sel > 1
    elseif key == "Down"
      rows_f = if h then Forwards.rows h else {}
      state.fwd_sel += 1 if state.fwd_sel < #rows_f
    elseif key == "Enter" or (ev.text == " ")
      if h
        rows_f = Forwards.rows h
        if r = rows_f[state.fwd_sel]
          was_on = r.on
          Forwards.toggle h, r.key
          save_hosts!
          word = if was_on then "off" else "on"
          state.status_msg = "Forward -#{r.flag} #{r.spec} turned #{word} (saved)."
    render!
    return

  if state.mode == "new"
    field_keys = { "name", "host", "port", "user", "identity_file", "use_agent", "local_forwards", "remote_forwards" }
    cur_k = field_keys[state.form_idx]
    if key == "Escape"
      state.edit_idx = nil
      state.mode = "list"
    elseif key == "Tab" or key == "Down"
      state.form_idx = (state.form_idx % #field_keys) + 1
    elseif key == "Up"
      state.form_idx = if state.form_idx <= 1 then #field_keys else state.form_idx - 1
    elseif key == "Enter"
      if state.form.host\match("%S")
        entry =
          name: if state.form.name\match("%S") then state.form.name else state.form.host
          host: state.form.host\match "^%s*(.-)%s*$"
          port: tonumber(state.form.port) or 22
          user: state.form.user\match "^%s*(.-)%s*$"
          identity_file: state.form.identity_file\match "^%s*(.-)%s*$"
          use_agent: Auth.parse_flag state.form.use_agent
          -- ssh-09b: semicolon-separated saved forward lists (nil when empty,
          -- so old-shape entries stay byte-identical on disk).
          local_forwards: Auth.split_specs state.form.local_forwards
          remote_forwards: Auth.split_specs state.form.remote_forwards
        if state.edit_idx and state.hosts[state.edit_idx]
          state.hosts[state.edit_idx] = entry
        else
          table.insert state.hosts, entry
        state.edit_idx = nil
        save_hosts!
        apply_filter!
        state.selected = #state.filtered if state.selected > #state.filtered
        state.mode = "list"
        state.status_msg = "Saved '#{entry.name}' to ssh_hosts.moon"
      else
        state.status_msg = "Host is required."
    elseif key == "Backspace"
      v = state.form[cur_k] or ""
      state.form[cur_k] = v\sub(1, #v - 1) if #v > 0
    elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
      state.form[cur_k] = (state.form[cur_k] or "") .. ev.text
    render!
    return

  -- mode == "list"
  ctrl_ch = if ev.ctrl and ev.text then ev.text\lower! else nil
  if key == "Escape"
    close_ui!
    return
  elseif key == "Up"
    state.selected -= 1 if state.selected > 1
  elseif key == "Down"
    state.selected += 1 if state.selected < #state.filtered
  elseif key == "PageUp"
    state.selected = math.max(1, state.selected - 10)
  elseif key == "PageDown"
    state.selected = math.min(#state.filtered, state.selected + 10) if #state.filtered > 0
  elseif key == "Home"
    state.selected = 1 if #state.filtered > 0
  elseif key == "End"
    state.selected = #state.filtered if #state.filtered > 0
  elseif key == "Enter"
    cur = state.filtered[state.selected]
    if cur
      close_ui!
      connect_host cur.host
      return
  elseif ctrl_ch == "q"
    state.mode = "quick"
    state.quick_input = ""
    state.parse_local = false
    state.parse_remote = false
  elseif ctrl_ch == "n"
    state.mode = "new"
    state.edit_idx = nil
    state.form_idx = 1
    state.form = { name: "", host: "", port: "22", user: "", identity_file: "", use_agent: "yes", local_forwards: "", remote_forwards: "" }
  elseif ctrl_ch == "e"
    cur = state.filtered[state.selected]
    if cur
      h = cur.host
      state.mode = "new"
      state.edit_idx = cur.idx
      state.form_idx = 1
      state.form = {
        name: h.name or ""
        host: h.host or ""
        port: tostring(h.port or 22)
        user: h.user or ""
        identity_file: h.identity_file or ""
        use_agent: if h.use_agent == false then "no" else "yes"
        local_forwards: if h.local_forwards then table.concat(h.local_forwards, "; ") else ""
        remote_forwards: if h.remote_forwards then table.concat(h.remote_forwards, "; ") else ""
      }
  elseif ctrl_ch == "k"
    cur = state.filtered[state.selected]
    if cur
      h = cur.host
      state.mode = "new"
      state.edit_idx = nil
      state.form_idx = 1
      state.form = {
        name: (h.name or h.host or "") .. " (Copy)"
        host: h.host or ""
        port: tostring(h.port or 22)
        user: h.user or ""
        identity_file: h.identity_file or ""
        use_agent: if h.use_agent == false then "no" else "yes"
        local_forwards: if h.local_forwards then table.concat(h.local_forwards, "; ") else ""
        remote_forwards: if h.remote_forwards then table.concat(h.remote_forwards, "; ") else ""
      }
  elseif ctrl_ch == "d"
    cur = state.filtered[state.selected]
    if cur
      removed = table.remove state.hosts, cur.idx
      save_hosts!
      apply_filter!
      state.status_msg = "Removed '#{removed.name}'" if removed
  elseif ctrl_ch == "f"
    -- ssh-09b: open the per-site forward manager for the selected site.
    cur = state.filtered[state.selected]
    if cur
      if #Forwards.rows(cur.host) == 0
        state.status_msg = "'#{cur.host.name}' has no saved forwards (edit it, Ctrl+E, Loc/Rem Fwds fields)."
      else
        state.mode = "forwards"
        state.fwd_sel = 1
  elseif key == "Backspace"
    if #state.filter > 0
      state.filter = state.filter\sub(1, #state.filter - 1)
      apply_filter!
  elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
    state.filter ..= ev.text
    apply_filter!
  render!

open_ui = (mode) ->
  -- ssh-05: clear the status line BEFORE loading so a migrate/scrub notice
  -- from load_hosts survives into the first render.
  state.filter = ""
  state.status_msg = ""
  load_hosts!
  state.mode = mode or "list"
  state.quick_input = ""
  state.parse_local = false
  state.parse_remote = false
  apply_filter!
  state.open = true
  pyro.tui.open
    -- m2-07: explicit TUI kind — fixed grid Popup TUI.
    kind: "popup"
    -- m2-05: the keys the F1 dialog shows while this popup owns the keyboard.
    context: "popup.ssh_terminal.list"
    cols: state.cols
    rows: state.rows
    window: false
    on_key: on_key
    on_close: ->
      state.open = false
  render!

pyro.command "open", (-> open_ui("list")), "SSH: Connect / Manage Destinations"
pyro.command "quick", (-> open_ui("quick")), "SSH: Quick Connect"

-- ssh-10: cross-open from an SFTP pane: open right onto that folder (the
-- host-key gate runs first, exactly like every other dial). A handoff
-- queued while this plugin slept is drained now, at load.
open_from_handoff = (payload) ->
  entry, err = Handoff.ssh_entry payload
  if entry
    connect_host entry
  else
    pyro.alert "Open in SSH Terminal", tostring(err)

pyro.on "pyro.open_ssh_here", open_from_handoff

pending_handoff = pyro._handoff and Handoff.take(pyro._handoff, "pyro.open_ssh_here")
open_from_handoff pending_handoff if pending_handoff

on_deactivate = ->
  if state.open
    state.open = false
    pyro.tui.close!

{ :on_deactivate, :pad_right, :Disconnect, :HostKeyGate, :Auth, :Sessions, :SessionLog, :Forwards, :Handoff }
