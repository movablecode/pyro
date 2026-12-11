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
  quick: "" -- sftp-10: quick-connect input buffer (Ctrl+O)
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
    table.insert lines, "  { name: #{quote_moon_str h.name}, protocol: #{quote_moon_str h.protocol}, host: #{quote_moon_str h.host}, port: #{port_num}, user: #{quote_moon_str h.user}, password: #{quote_moon_str h.password}, identity_file: #{quote_moon_str h.identity_file}, last_dir: #{quote_moon_str h.last_dir} }"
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
          last_dir: tostring(item.last_dir or "") -- sftp-10: remembered folder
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

-- Pane multi-selection model (sftp-01). Pure state + operations, no UI/IO, so it is
-- unit-testable: the plugin exports it and Rust tests drive it directly. State shape:
--   { sel: { [index] = true }, anchor: index|nil }
-- Methods take the model as their first argument.
selection_model_impl =
  new: ->
    { sel: {}, anchor: nil }

  clear: (m) ->
    m.sel = {}
    m.anchor = nil
    m

  -- Space / Ctrl+T on the cursor row: flip membership, keep everything else selected.
  toggle: (m, idx) ->
    if m.sel[idx]
      m.sel[idx] = nil
    else
      m.sel[idx] = true
    m.anchor = idx
    m

  has: (m, idx) ->
    m.sel[idx] ~= nil

  -- Shift+Up/Down: contiguous range from anchor (or idx when unset) through idx.
  range: (m, idx, count) ->
    first = m.anchor or idx
    lo = math.min first, idx
    hi = math.max first, idx
    hi = math.min hi, count if count
    for i = lo, hi
      m.sel[i] = true
    m.anchor = idx
    m

  select_all: (m, count) ->
    for i = 1, count or 0
      m.sel[i] = true
    m.anchor = nil
    m

  count_selected: (m) ->
    n = 0
    for _ in pairs m.sel
      n += 1
    n

  total_size: (m, entries) ->
    total = 0
    for idx in pairs m.sel
      e = entries and entries[idx]
      if e and not e.is_dir
        total += e.size or 0
    total

  -- Directory contents changed: indices point at the previous listing, so drop
  -- the whole selection (FileZilla parity). Same reset as clear; kept as a named
  -- method because the panes call it from their dir-refresh paths.
  dir_changed: (m) ->
    m.sel = {}
    m.anchor = nil
    m

  -- Footer text like " 3 selected (12.4K)"; " 0 selected (0B)" when empty.
  footer: (m, entries) ->
    n = 0
    total = 0
    for idx in pairs m.sel
      n += 1
      e = entries and entries[idx]
      if e and not e.is_dir
        total += e.size or 0
    " #{n} selected (#{fmt_size total})"

export SelectionModel = selection_model_impl

-- Pure bulk-transfer helpers (sftp-02): no pyro.* calls, unit tested.
-- Every bulk upload/download asks the human first; the answer defaults to No.
export BulkTransfer = {}

BulkTransfer.fmt_bytes = (n) ->
  n = tonumber(n) or 0
  if n < 1024
    "#{n} B"
  elseif n < 1024 * 1024
    string.format "%.1f KB", n / 1024
  elseif n < 1024 * 1024 * 1024
    string.format "%.1f MB", n / (1024 * 1024)
  else
    string.format "%.1f GB", n / (1024 * 1024 * 1024)

-- Sum of the sizes of the selected regular files (dirs never count).
BulkTransfer.sum_sizes = (items) ->
  total = 0
  for it in *(items or {})
    unless it.is_dir
      total += tonumber(it.size) or 0
  total

-- Confirmation prompt: "Download 12 items (34.5 MB) to /local/path? [y/N]"
BulkTransfer.confirm_text = (verb, items, target) ->
  n = 0
  for it in *(items or {})
    unless it.is_dir
      n += 1
  verb = verb or "Transfer"
  unit = if n == 1 then "item" else "items"
  "#{verb} #{n} #{unit} (#{BulkTransfer.fmt_bytes BulkTransfer.sum_sizes(items)}) to #{target}? [y/N]"

-- Only an explicit yes proceeds; empty/nil/everything else = No.
BulkTransfer.is_yes = (input) ->
  s = (tostring(input or "")\match("^%s*(.-)%s*$"))\lower!
  s == "y" or s == "yes"

-- Transfer plan for the non-dir entries: list of {name, src, dest, size}.
-- join_src/join_dest are caller-supplied so remote "/" paths and local
-- platform paths each use their own joiner (pure: no pyro.fs here).
BulkTransfer.plan_pairs = (entries, src_base, dest_base, join_src, join_dest) ->
  join_dest = join_dest or join_src
  out = {}
  for e in *(entries or {})
    if e and not e.is_dir and e.name and e.name ~= "" and e.name ~= ".."
      table.insert out, {
        name: e.name
        src: join_src src_base, e.name
        dest: join_dest dest_base, e.name
        size: tonumber(e.size) or 0
      }
  out

-- Overwrite policy (sftp-03). Pure decision helpers for transfers whose target
-- already exists: Overwrite / Skip / Overwrite-if-newer / Rename, plus an
-- "apply to all remaining" memory kept in a plain state table.
export OverwritePolicy = {}

OverwritePolicy.POLICIES = { "overwrite", "skip", "newer", "rename" }

OverwritePolicy.label = (policy) ->
  if policy == "overwrite"
    "Overwrite"
  elseif policy == "skip"
    "Skip"
  elseif policy == "newer"
    "Overwrite if newer"
  elseif policy == "rename"
    "Rename"
  else
    "Ask"

-- Map a pressed key to a policy. Unknown keys (and Esc/Enter) are ignored.
OverwritePolicy.key_policy = (key) ->
  return nil unless key
  k = tostring(key)\lower!
  if k == "o"
    "overwrite"
  elseif k == "s"
    "skip"
  elseif k == "i"
    "newer"
  elseif k == "r"
    "rename"
  else
    nil

-- An uppercase key means "apply this to all remaining transfers".
OverwritePolicy.is_apply_all = (key) ->
  return false unless key
  return true if tostring(key)\match("^%u$")
  false

-- "a.txt" => "a", ".txt". Leading dots (hidden files) and trailing dots keep
-- the whole name as the base so generated names stay readable.
OverwritePolicy.split_ext = (name) ->
  n = tostring name or ""
  i = n\find "%.[^.]-$"
  return n, "" if not i or i <= 1 or i >= #n
  n\sub(1, i - 1), n\sub(i)

-- FileZilla-style "file (1).ext": first candidate free of `taken`, which may be
-- a sequence of names or a name => true set.
OverwritePolicy.unique_name = (name, taken) ->
  used = {}
  if type(taken) == "table"
    if #taken > 0
      for item in *taken
        used[tostring item] = true
    else
      for k, v in pairs taken
        used[tostring k] = true if v
  n = tostring name or ""
  return n unless used[n]
  base, ext = OverwritePolicy.split_ext n
  i = 1
  while true
    cand = "#{base} (#{i})#{ext}"
    return cand unless used[cand]
    i += 1

-- decide(opts) -> { policy, action, name, reason }
-- action: "ask" | "overwrite" | "skip" | "rename"; `name` is the destination
-- file name to use (changed only under the rename policy).
OverwritePolicy.decide = (opts) ->
  o = opts or {}
  name = tostring(o.name or "")
  policy = o.policy
  out = { policy: policy, action: "ask", name: name }
  unless o.exists
    out.action = "overwrite"
    out.reason = "target does not exist"
    return out
  if policy == "overwrite"
    out.action = "overwrite"
    out.reason = "policy overwrite"
  elseif policy == "skip"
    out.action = "skip"
    out.reason = "policy skip"
  elseif policy == "newer"
    sm, dm = tonumber(o.src_mtime), tonumber(o.dst_mtime)
    if sm and dm
      if sm > dm
        out.action = "overwrite"
        out.reason = "source is newer"
      else
        out.action = "skip"
        out.reason = "target is not older"
    else
      -- Pane listings carry no timestamps, so fall back to size ("differs").
      if tonumber(o.src_size) != tonumber(o.dst_size)
        out.action = "overwrite"
        out.reason = "size differs (timestamps unavailable)"
      else
        out.action = "skip"
        out.reason = "same size (timestamps unavailable)"
  elseif policy == "rename"
    out.action = "rename"
    out.name = OverwritePolicy.unique_name name, o.taken
    out.reason = "policy rename"
  else
    out.action = "ask"
    out.reason = "no policy set"
  out

-- "apply to all remaining" state: a plain table the UI can hold per session.
OverwritePolicy.new_state = ->
  {}

OverwritePolicy.remember = (state, policy) ->
  if state
    state.apply_all = policy
  state

OverwritePolicy.reset_state = (state) ->
  if state
    state.apply_all = nil
  state

-- decide, but honour the remembered policy when the caller has none.
OverwritePolicy.resolve = (state, opts) ->
  o = opts or {}
  remembered = if o.policy then nil else state and state.apply_all
  return OverwritePolicy.decide(o) unless remembered
  merged = {}
  for k, v in pairs o
    merged[k] = v
  merged.policy = remembered
  out = OverwritePolicy.decide merged
  out.all = true
  out

OverwritePolicy.prompt_text = (opts) ->
  o = opts or {}
  dst_sz = tonumber(o.dst_size) or 0
  src_sz = tonumber(o.src_size) or 0
  "Overwrite '#{o.name or ""}' in #{o.target or ""}? exists #{fmt_size dst_sz}, src #{fmt_size src_sz}. [O]ver [S]kip [I]f-newer [R]name"

-- Transfer Queue (sftp-04): pure state machine shared by both panes.
-- States: queued -> active -> done | failed | cancelled. Only one active item
-- at a time (the sftp worker serializes transfers anyway). Cancelling the
-- active item returns "abort" so the caller can drop/ignore its late event.
export TransferQueue = {}

TransferQueue.fmt_bytes = (n) ->
  n = tonumber(n) or 0
  if n < 1024
    "#{n} B"
  elseif n < 1024 * 1024
    string.format "%.1f KB", n / 1024
  elseif n < 1024 * 1024 * 1024
    string.format "%.1f MB", n / (1024 * 1024)
  else
    string.format "%.1f GB", n / (1024 * 1024 * 1024)

TransferQueue.new = ->
  { items: {}, next_id: 1, active_id: nil }

TransferQueue.find = (q, id) ->
  for it in *q.items
    return it if it.id == id
  nil

TransferQueue.enqueue = (q, spec) ->
  it =
    id: q.next_id
    kind: spec.kind or "upload" -- "upload" | "download"
    name: spec.name or ""
    src: spec.src or ""
    dest: spec.dest or ""
    size: tonumber(spec.size) or 0
    resume_from: tonumber(spec.resume_from) -- sftp-08: partial-copy offset (nil = full copy)
    state: "queued"
    done: 0
    error: nil
    retries: 0
  q.next_id += 1
  table.insert q.items, it
  it

-- Returns the item started, or nil if one is already active / nothing queued.
TransferQueue.start_next = (q) ->
  return nil if q.active_id
  for it in *q.items
    if it.state == "queued"
      it.state = "active"
      it.error = nil
      q.active_id = it.id
      return it
  nil

TransferQueue.progress = (q, id, done, total) ->
  it = TransferQueue.find q, id
  return nil if not it or (it.state ~= "active" and it.state ~= "queued")
  it.size = tonumber(total) or it.size
  d = math.max 0, tonumber(done) or it.done
  it.done = if it.size > 0 and d > it.size then it.size else d
  it

TransferQueue.complete = (q, id, bytes) ->
  it = TransferQueue.find q, id
  return nil if not it or it.state ~= "active"
  it.state = "done"
  it.done = tonumber(bytes) or it.size
  if it.size <= 0 or it.done > it.size then it.size = it.done
  it.error = nil
  q.active_id = nil if q.active_id == id
  it

TransferQueue.fail = (q, id, err) ->
  it = TransferQueue.find q, id
  return nil if not it or it.state ~= "active"
  it.state = "failed"
  it.error = tostring(err or "error")
  q.active_id = nil if q.active_id == id
  it

-- Returns "cancelled" (was queued), "abort" (was active; caller must abort /
-- ignore its transfer), or nil for terminal states.
TransferQueue.cancel = (q, id) ->
  it = TransferQueue.find q, id
  return nil if not it
  if it.state == "queued"
    it.state = "cancelled"
    return "cancelled"
  if it.state == "active"
    it.state = "cancelled"
    q.active_id = nil
    return "abort"
  nil

-- Cancels queued + active; returns the active id that must be aborted (or nil).
TransferQueue.cancel_all = (q) ->
  aborted = nil
  for it in *q.items
    if it.state == "queued"
      it.state = "cancelled"
    elseif it.state == "active"
      it.state = "cancelled"
      aborted = it.id
  q.active_id = nil
  aborted

-- Re-queues every failed item; returns the count re-queued.
TransferQueue.retry_failed = (q) ->
  n = 0
  for it in *q.items
    if it.state == "failed"
      it.state = "queued"
      it.error = nil
      it.retries = (it.retries or 0) + 1
      n += 1
  n

TransferQueue.counts = (q) ->
  c = { queued: 0, active: 0, done: 0, failed: 0, cancelled: 0 }
  for it in *q.items
    c[it.state] = (c[it.state] or 0) + 1
  c

-- Total progress across non-cancelled items, 0..100 (100 when idle/empty).
TransferQueue.stats = (q) ->
  c = TransferQueue.counts q
  total = 0
  finished = 0
  for it in *q.items
    if it.state ~= "cancelled"
      total += it.size
      finished += it.done
  pct = if total <= 0 then (if c.queued + c.active + c.failed > 0 then 0 else 100) else math.floor finished * 100 / total
  { :c, :total, :finished, :pct, active_id: q.active_id }

TransferQueue.summary_text = (q) ->
  s = TransferQueue.stats q
  if #q.items == 0
    return "Queue empty"
  "Queue #{s.c.queued}q #{s.c.active}a #{s.c.done}d #{s.c.failed}f | #{TransferQueue.fmt_bytes s.finished}/#{TransferQueue.fmt_bytes s.total} (#{s.pct}%)"

TransferQueue.line_text = (q, it) ->
  tag = if it.state == "queued"
    "[ q ]"
  elseif it.state == "active"
    "[ >> ]"
  elseif it.state == "done"
    "[ok ]"
  elseif it.state == "failed"
    "[!! ]"
  else
    "[ x ]"
  arrow = if it.kind == "download" then "v" else "^"
  base = "#{tag} #{arrow} #{it.name}"
  if it.state == "active" and it.size > 0
    pct = math.floor it.done * 100 / it.size
    "#{base}  #{pct}% #{TransferQueue.fmt_bytes it.done}/#{TransferQueue.fmt_bytes it.size}"
  elseif it.state == "failed"
    "#{base}  FAILED: #{it.error or ''}"
  else
    "#{base}  #{TransferQueue.fmt_bytes it.size}"

-- Transfer Log (sftp-13): append-only, capacity-capped ring of timestamped
-- transfer events (queued / done / failed / cancelled). Pure: callers pass
-- `time` (epoch seconds) so tests are deterministic. Failed entries carry the
-- error reason and line_text always shows it. Timestamps render UTC, matching
-- the pane's modified column (psort.mod_text).
export TransferLog = {}

TransferLog.DEFAULT_CAPACITY = 200
TransferLog.fmt_bytes = TransferQueue.fmt_bytes

TransferLog.new = (capacity) ->
  { entries: {}, capacity: math.max(tonumber(capacity) or TransferLog.DEFAULT_CAPACITY, 1), next_id: 1 }

TransferLog.fmt_time = (t) ->
  t = tonumber(t)
  return "--:--:--" unless t and t > 0
  os.date "!%H:%M:%S", t

-- spec: { time, kind, name, size, status, error }. Returns the entry.
TransferLog.record = (log, spec) ->
  s = spec or {}
  entry = {
    id: log.next_id
    time: tonumber(s.time) or 0
    kind: s.kind or "upload"
    name: s.name or ""
    size: tonumber(s.size) or 0
    status: s.status or "queued"
    error: s.error
  }
  log.next_id += 1
  table.insert log.entries, entry
  while #log.entries > log.capacity
    table.remove log.entries, 1
  entry

-- Last n entries (<= n), oldest first; the panel renders this tail.
TransferLog.tail = (log, n) ->
  n = math.max(tonumber(n) or 0, 0)
  out = {}
  len = #log.entries
  for i = math.max(1, len - n + 1), len
    table.insert out, log.entries[i]
  out

TransferLog.line_text = (e) ->
  return "" unless e
  ts = TransferLog.fmt_time e.time
  arrow = if e.kind == "download" then "v" else "^"
  if e.status == "failed"
    "[#{ts}] #{arrow} #{e.name} FAILED: #{e.error or "error"}"
  elseif e.status == "done"
    "[#{ts}] #{arrow} #{e.name} done (#{TransferLog.fmt_bytes e.size})"
  elseif e.status == "cancelled"
    "[#{ts}] #{arrow} #{e.name} cancelled"
  else
    "[#{ts}] #{arrow} #{e.name} queued (#{TransferLog.fmt_bytes e.size})"

TransferLog.summary = (log) ->
  done = 0
  failed = 0
  for e in *log.entries
    if e.status == "done"
      done += 1
    elseif e.status == "failed"
      failed += 1
  "#{#log.entries} events | #{done} done, #{failed} failed | cap #{log.capacity}"

-- Pure recursive directory-transfer helpers (sftp-05a): no pyro.* calls, unit tested.
-- collect_tree() gathers a nested tree from any list_fn; build() turns a tree into
-- an ordered op list that recreates the relative tree at the destination:
-- mkdir top-down (creates the missing dirs), then copy files. ".."/"." never travel.
export RecursePlan = {}

RecursePlan.MAX_DEPTH = 12

RecursePlan.join_slash = (base, name) ->
  return name if not base or base == "" or base == "."
  if base\sub(#base) == "/" then base .. name else base .. "/" .. name

RecursePlan.fmt_bytes = (n) ->
  n = tonumber(n) or 0
  if n < 1024
    "#{n} B"
  elseif n < 1024 * 1024
    string.format "%.1f KB", n / 1024
  elseif n < 1024 * 1024 * 1024
    string.format "%.1f MB", n / (1024 * 1024)
  else
    string.format "%.1f GB", n / (1024 * 1024 * 1024)

-- list_fn(path) returns a flat entries list ({ name, is_dir, size }, like
-- pyro.fs.list_dir entries); join_fn defaults to "/" joins. opts:
-- { skip_hidden = bool, max_depth = number }. Symlink loops are bounded by max_depth.
RecursePlan.collect_tree = (dir_name, dir_path, list_fn, join_fn, opts) ->
  opts = opts or {}
  join_fn = join_fn or RecursePlan.join_slash
  max_depth = tonumber(opts.max_depth) or RecursePlan.MAX_DEPTH
  walk = (name, path, depth) ->
    node = { name: name, is_dir: true, entries: {} }
    for e in *(list_fn(path) or {})
      if e and e.name and e.name ~= "" and e.name ~= "." and e.name ~= ".."
        hidden = e.name\sub(1, 1) == "." and #e.name > 1
        unless hidden and opts.skip_hidden
          child_path = join_fn path, e.name
          if e.is_dir
            if depth < max_depth
              table.insert node.entries, walk(e.name, child_path, depth + 1)
          else
            table.insert node.entries, { name: e.name, size: tonumber(e.size) or 0 }
    node
  walk dir_name, dir_path, 1

-- tree node: dir = { name, is_dir = true, entries = { children } }; file = { name, size }.
-- Returns ops in execution order: { op = "mkdir", name, dest } (parent before every
-- child/copy) and { op = "copy", name, src, dest, size }. Deeper than MAX_DEPTH is
-- silently truncated. join_dest defaults to join_src.
RecursePlan.build = (tree, src_base, dest_base, join_src, join_dest, opts) ->
  opts = opts or {}
  join_dest = join_dest or join_src
  ops = {}
  walk = (node, src_dir, dest_dir, depth) ->
    src_p = join_src src_dir, node.name
    dest_p = join_dest dest_dir, node.name
    if not node.is_dir
      table.insert ops, { op: "copy", name: node.name, src: src_p, dest: dest_p, size: tonumber(node.size) or 0 }
    else
      table.insert ops, { op: "mkdir", name: node.name, dest: dest_p }
      if depth < RecursePlan.MAX_DEPTH
        for child in *(node.entries or {})
          if child and child.name and child.name ~= "" and child.name ~= "." and child.name ~= ".."
            hidden = child.name\sub(1, 1) == "." and #child.name > 1
            unless hidden and opts.skip_hidden
              walk child, src_p, dest_p, depth + 1
  if tree and tree.name and tree.name ~= "" and tree.name ~= "." and tree.name ~= ".."
    walk tree, src_base, dest_base, 1
  ops

-- Counts for the confirm prompt: dirs created, files copied, total bytes.
RecursePlan.stats = (ops) ->
  dirs = 0
  files = 0
  size = 0
  for op in *(ops or {})
    if op.op == "mkdir"
      dirs += 1
    elseif op.op == "copy"
      files += 1
      size += tonumber(op.size) or 0
  { :dirs, :files, :size }

-- "Upload 5 files in 3 dirs (12.3 KB) to /srv/app/proj? [y/N]" (default No).
RecursePlan.confirm_text = (verb, ops, target) ->
  st = RecursePlan.stats ops
  verb = verb or "Transfer"
  file_unit = if st.files == 1 then "file" else "files"
  dir_unit = if st.dirs == 1 then "dir" else "dirs"
  dir_txt = if st.dirs > 0 then " in #{st.dirs} #{dir_unit}" else ""
  "#{verb} #{st.files} #{file_unit}#{dir_txt} (#{RecursePlan.fmt_bytes(st.size)}) to #{target}? [y/N]"

-- Async sibling of collect_tree for remote trees (sftp-05b): pyro.sftp.list_dir is
-- event-driven, so a sync list_fn cannot work there. The collector hands out the
-- dir paths to list (next_path) and takes each dir_listed payload back (feed);
-- once done(), tree() yields the very nested tree build() consumes. feed() returns
-- false for paths it never asked for (a user refresh landing mid-scan). Same
-- "."/".." rules, skip_hidden opt-out, seen-guard, and MAX_DEPTH cut as
-- collect_tree. Pure: no pyro.* calls, unit tested.
RecursePlan.new_collector = (root_name, root_path, opts) ->
  opts = opts or {}
  c =
    root_name: root_name
    root_path: root_path
    max_depth: tonumber(opts.max_depth) or RecursePlan.MAX_DEPTH
    skip_hidden: not not opts.skip_hidden
    todo: { { path: root_path, depth: 1 } }
    seen: { [root_path]: true }
    listed: {}

  c.next_path = () ->
    item = c.todo[1]
    if item then item.path else nil

  c.pending = () -> #c.todo

  c.scanned = () ->
    n = 0
    for _ in pairs(c.listed)
      n += 1
    n

  c.done = () -> #c.todo == 0

  c.feed = (path, entries) ->
    idx = nil
    for i, item in ipairs c.todo
      if item.path == path
        idx = i
        break
    return false unless idx
    item = table.remove c.todo, idx
    rec = { files: {}, dirs: {} }
    for e in *(entries or {})
      if e and e.name and e.name ~= "" and e.name ~= "." and e.name ~= ".."
        hidden = e.name\sub(1, 1) == "." and #e.name > 1
        unless hidden and c.skip_hidden
          if e.is_dir
            child = RecursePlan.join_slash path, e.name
            -- Deeper than the cap: dropped entirely, exactly like collect_tree.
            if item.depth < c.max_depth
              unless c.seen[child]
                c.seen[child] = true
                table.insert c.todo, { path: child, depth: item.depth + 1 }
              table.insert rec.dirs, { name: e.name, path: child }
          else
            table.insert rec.files, { name: e.name, size: tonumber(e.size) or 0 }
    c.listed[path] = rec
    true

  c.tree = () ->
    build = (name, path) ->
      node = { name: name, is_dir: true, entries: {} }
      rec = c.listed[path]
      if rec
        for f in *rec.files
          table.insert node.entries, { name: f.name, size: f.size }
        for d in *rec.dirs
          table.insert node.entries, build(d.name, d.path)
      node
    build c.root_name, c.root_path

  c

-- Pure file-operation command builders (sftp-06): rename / delete / mkdir / chmod.
-- plan() turns (pane, cwd, op, entry, opts) into a command table { api, fn, ... }
-- consumable by run_op(); confirm_text() is the counted [y/N] prompt line.
fops = {}

fops.fmt_size = fmt_size

fops.parse_mode = (s) ->
  return nil unless s
  t = tostring(s)\gsub("%s", "")
  if (#t == 3 or #t == 4) and t\match("^[0-7]+$")
    tonumber t, 8
  else
    nil

fops.mode_text = (m) ->
  if m and m >= 0 and m <= 511
    string.format "%03o", m
  else
    "?"

fops.total_size = (items) ->
  n = 0
  if items
    for it in *items
      n += (it.size or 0) unless it.is_dir
  n

valid_base_name = (name) ->
  return false unless name and name ~= "" and name ~= "." and name ~= ".."
  not name\find("[/\\]")

fops.plan = (pane, cwd, op, entry, opts) ->
  opts = opts or {}
  return nil, "unknown pane" unless pane == "local" or pane == "remote"
  api = if pane == "remote" then "sftp" else "fs"
  joiner = if pane == "remote" then join_remote else pyro.fs.join
  if op == "delete"
    return nil, "no target" unless entry and entry.name and entry.name ~= ".."
    { :api, fn: "remove", path: joiner(cwd, entry.name), is_dir: entry.is_dir or false }
  elseif op == "rename"
    return nil, "no target" unless entry and entry.name and entry.name ~= ".."
    nn = opts.new_name and (opts.new_name\match "^%s*(.-)%s*$")
    return nil, "empty name" unless nn and nn ~= ""
    return nil, "invalid name" unless valid_base_name nn
    return nil, "unchanged" if nn == entry.name
    { :api, fn: "rename", from: joiner(cwd, entry.name), to: joiner(cwd, nn), is_dir: entry.is_dir or false }
  elseif op == "mkdir"
    nm = opts.name and (opts.name\match "^%s*(.-)%s*$")
    return nil, "invalid name" unless valid_base_name nm
    { :api, fn: "mkdir", path: joiner(cwd, nm), is_dir: true }
  elseif op == "chmod"
    return nil, "no target" unless entry and entry.name and entry.name ~= ".."
    m = opts.mode
    return nil, "invalid mode" unless m and m >= 0 and m <= 511 and m == math.floor(m)
    { :api, fn: "chmod", path: joiner(cwd, entry.name), mode: m, is_dir: entry.is_dir or false }
  else
    nil, "unsupported op: #{op}"

fops.confirm_text = (op, pane, cwd, items, opts) ->
  opts = opts or {}
  items = items or {}
  n = #items
  noun = if n == 1 then "item" else "items"
  sz = fops.fmt_size(fops.total_size(items))
  if op == "delete"
    extra = if pane == "local" and items[1] and items[1].is_dir then " (empty dirs only)" else ""
    "Delete #{n} #{noun} (#{sz}) in #{cwd}#{extra}? [y/N]"
  elseif op == "chmod"
    "chmod #{fops.mode_text(opts.mode)} #{n} #{noun} (#{sz}) in #{cwd}? [y/N]"
  elseif op == "rename"
    old = items[1] and items[1].name or ""
    "Rename '#{old}' -> '#{opts.new_name or ''}' in #{cwd}? [y/N]"
  elseif op == "mkdir"
    "Create #{opts.path or ''}? [y/N]"
  else
    "Confirm #{op} in #{cwd}? [y/N]"

-- Pure pane sort/column helpers (sftp-07): sort by name / size / modified / perms,
-- asc/desc toggle, dirs first. A ".." entry in first position always stays on top.
psort = {}

psort.is_column = (c) ->
  c == "name" or c == "size" or c == "modified" or c == "perms"

-- -1/0/1; case-insensitive first, byte-wise tiebreak (so "Apple" < "apple").
cmp_name = (a, b) ->
  an = tostring(a or "")
  bn = tostring(b or "")
  al = an\lower!
  bl = bn\lower!
  if al < bl
    return -1
  if al > bl
    return 1
  if an < bn
    return -1
  if an > bn
    return 1
  0

cmp_num = (a, b) ->
  x = tonumber(a) or 0
  y = tonumber(b) or 0
  if x < y then -1 elseif x > y then 1 else 0

cmp_str = (a, b) ->
  x = tostring(a or "")
  y = tostring(b or "")
  if x < y then -1 elseif x > y then 1 else 0

-- compare(a, b, column, desc, dirs_first) -> -1/0/1 (strict weak ordering).
-- Ties on non-name columns break by name asc; missing size/mtime count as 0,
-- so entries without mtime sort oldest-first.
psort.compare = (a, b, column, desc, dirs_first) ->
  unless a and b
    return 0
  if dirs_first != false and (not not a.is_dir) != (not not b.is_dir)
    if a.is_dir
      return -1
    return 1
  r = if column == "size"
    cmp_num(a.size, b.size)
  elseif column == "modified"
    cmp_num(tonumber(a.mtime) or 0, tonumber(b.mtime) or 0)
  elseif column == "perms"
    cmp_str(a.perms, b.perms)
  else
    cmp_name(a.name, b.name)
  if r != 0
    if desc
      return -r
    return r
  if column == "name"
    return 0
  cmp_name(a.name, b.name)

-- New table, never mutates input. Leading ".." stays pinned first.
psort.sort_entries = (entries, column, desc, dirs_first) ->
  out = {}
  rest = {}
  if entries
    for i, e in ipairs entries
      if i == 1 and e.name == ".."
        table.insert out, e
      else
        table.insert rest, e
  table.sort rest, (a, b) -> psort.compare(a, b, column, desc, dirs_first) < 0
  for e in *rest
    table.insert out, e
  out

-- Column-header toggle: same column flips asc/desc, new column starts asc.
psort.toggle = (column, desc, col) ->
  return column, desc unless psort.is_column col
  if col == column
    return col, not desc
  return col, false

psort.any = (list, k) ->
  if list
    for e in *list
      v = e[k]
      if v != nil and v != "" and v != 0
        return true
  false

psort.mod_text = (e) ->
  t = tonumber(e and e.mtime)
  if t and t > 0
    return os.date("!%Y-%m-%d", t)
  return "--"

psort.col_header = (column, desc) ->
  mark = ""
  if psort.is_column(column)
    if desc
      mark = "v"
    else
      mark = "^"
  cells = {
    { "name", "Name", 10 }
    { "size", "Size", 7 }
    { "modified", "Mod", 12 }
    { "perms", "Perms", 11 }
  }
  out = " "
  for c in *cells
    suffix = ""
    suffix = mark if c[1] == column
    out ..= pad_right(c[2] .. suffix, c[3])
  out

-- One list row: name | perms? | mod? | right-aligned size. Cells shown only
-- when the pane has the data (opts.has_perms / opts.has_mod).
psort.line = (e, width, opts) ->
  return nil unless e
  opts = opts or {}
  tag = if e.is_dir then "/" else ""
  perm_w = if opts.has_perms then 11 else 0
  mod_w = if opts.has_mod then 12 else 0
  sz = if e.is_dir then "<DIR>" else fmt_size(e.size)
  sz = string.rep(" ", math.max(7 - #sz, 0)) .. sz
  name_w = math.max(width - 3 - 7 - perm_w - mod_w, 10)
  s = " " .. pad_right(e.name .. tag, name_w)
  if opts.has_perms
    s ..= pad_right(" " .. tostring(e.perms or ""), 11)
  if opts.has_mod
    s ..= pad_right(" " .. psort.mod_text(e), 12)
  pad_right(s .. " " .. sz, width)

-- sftp-11: pure pane filter + hidden-toggle helpers (unit-tested from Rust via
-- mlua; no pyro.* calls). A pane's displayed list is always
-- apply(full_sorted_list, { pattern, show_hidden }): cursor, selection, and
-- transfer logic only ever index the filtered view, while the unfiltered list
-- stays available for target/conflict lookups.
PaneFilter = {}

-- Dotfiles are hidden. "."/".." and empty names are never treated as hidden.
PaneFilter.is_hidden = (name) ->
  return false unless name and name ~= "." and name ~= ".."
  name\sub(1, 1) == "." and #name > 1

-- Case-insensitive plain substring match; empty/nil pattern matches all.
PaneFilter.matches = (name, pattern) ->
  return true unless pattern and pattern ~= ""
  return false unless name
  tostring(name)\lower!\find(tostring(pattern)\lower!, 1, true) != nil

-- New list, never mutates input. A leading ".." always stays pinned first and
-- is never filtered out; hidden entries drop unless opts.show_hidden.
PaneFilter.apply = (entries, opts) ->
  opts = opts or {}
  out = {}
  if entries
    for i, e in ipairs entries
      if e
        if i == 1 and e.name == ".."
          table.insert out, e
        else
          unless not opts.show_hidden and PaneFilter.is_hidden(e.name)
            if PaneFilter.matches(e.name, opts.pattern)
              table.insert out, e
  out

-- Pane-title marker: "", " {src}", " {hidden}", or " {src|hidden}".
PaneFilter.badge = (opts) ->
  opts = opts or {}
  parts = {}
  p = opts.pattern
  if p and p ~= ""
    table.insert parts, p
  if opts.show_hidden
    table.insert parts, "hidden"
  return "" if #parts == 0
  " {" .. table.concat(parts, "|") .. "}"

-- Bottom status line after filtering/toggling; nil means nothing to report.
PaneFilter.status_text = (opts) ->
  opts = opts or {}
  p = opts.pattern
  if p and p ~= ""
    t = "Filter '#{p}': #{tonumber(opts.shown) or 0}/#{tonumber(opts.total) or 0}"
    if opts.show_hidden
      t ..= "  (hidden visible)"
    return t
  return "Hidden files shown (Ctrl+H to hide)" if opts.show_hidden
  nil

-- sftp-08: pure resume-offset decision helpers for interrupted/partial copies
-- (unit-tested from Rust via mlua; no pyro.* calls so they run anywhere).
Resume =
  -- Floored 0..100 completion percent for offset bytes of total.
  percent: (offset, total) ->
    return 0 unless total and total > 0
    off = math.max(0, math.floor(tonumber(offset) or 0))
    p = math.floor((off * 100) / total)
    math.min(100, math.max(0, p))

  -- Decide how to start a copy given the source size and the size of an
  -- existing (partial or stale) copy on the target side:
  --   "start"    -> no usable partial; copy from 0 (offset always 0)
  --   "resume"   -> append from offset (0 < offset < source_size)
  --   "complete" -> target already has every byte (offset == source_size)
  -- opts.enabled = false forces a fresh full copy (resume policy off).
  decide: (source_size, existing_size, opts) ->
    opts = opts or {}
    src = tonumber(source_size)
    ex = tonumber(existing_size)
    ex = 0 if not ex or ex < 0
    if opts.enabled ~= false and src and src > 0 and ex > 0 and ex <= src
      if ex == src
        { action: "complete", offset: ex, remaining: 0, percent: 100 }
      else
        pct = math.floor((ex * 100) / src)
        { action: "resume", offset: ex, remaining: src - ex, percent: math.min(100, math.max(0, pct)) }
    else
      -- unknown/garbage source size or a target bigger than the source
      -- (stale bytes) is never trusted: restart the copy from 0.
      { action: "start", offset: 0, remaining: src or 0, percent: 0 }

  status_text: (name, decision, source_size) ->
    d = decision or { action: "start", offset: 0, percent: 0 }
    if d.action == "resume"
      "Resuming #{name} from #{fmt_size(d.offset)} of #{fmt_size(source_size)} (#{d.percent}%)"
    elseif d.action == "complete"
      "Complete: #{name} already #{fmt_size(d.offset)} on target"
    else
      sz_txt = if source_size then fmt_size(source_size) else "?"
      "Starting #{name} (#{sz_txt})"

  -- Confirmation line shown only when a partial copy was found (nil otherwise),
  -- with a leading space so draw_tab can print it as the bottom status line.
  confirm_text: (name, decision, source_size, direction) ->
    return nil unless decision and decision.action and decision.action != "start"
    verb = if direction == "upload" then "Upload" else "Download"
    if decision.action == "resume"
      " #{verb} resume '#{name}' at #{fmt_size(decision.offset)} of #{fmt_size(source_size)} (#{decision.percent}%)? [y:Resume r:Restart Esc/n:Cancel]"
    else
      " #{verb} '#{name}' - target already has all #{fmt_size(source_size)}. Re-copy? [y/N Esc:Cancel]"

-- sftp-12: pure helpers for "open a remote file in the editor, upload it back
-- on save" (unit-tested from Rust via mlua; no pyro.* calls so they run
-- anywhere). A record (one per opened file) looks like:
--   { name, remote, lpath,                        -- identity
--     server_size, server_mtime,                  -- server snapshot at open /
--                                                 -- last resync
--     local_size, local_mtime,                    -- sync point of the scratch copy
--     await_upload, server_dirty }
RemoteEdit =
  MAX_FLAT: 100

  -- Deterministic scratch path for a remote file:
  --   <base>/remote-edit/<site-tag>/<remote path, "_"->"~" then "/"->"_">.
  -- The double substitution keeps it collision-free ("a/b" vs "a_b"), leading
  -- slashes collapse off the front, and long trees are capped by keeping the
  -- tail (the file name always survives).
  local_path: (base_dir, site_tag, remote_path) ->
    return nil unless base_dir and remote_path
    name = remote_path\match "[^/\\]+$"
    return nil unless name and name != "" and name != "." and name != ".."
    tag = ((site_tag or "site") .. "")\gsub("[^%w%-%.]", "_")
    flat = (remote_path .. "")\gsub("_", "~")\gsub("[/\\]", "_")\gsub("^%_+", "")
    flat = flat\sub(-100) if #flat > 100 -- cap at MAX_FLAT
    "#{base_dir}/remote-edit/#{tag}/#{flat}"

  new_record: (name, remote, lp, srv_size, srv_mtime) ->
    {
      :name, :remote, lpath: lp
      server_size: tonumber(srv_size) or 0
      server_mtime: tonumber(srv_mtime) or 0
      local_size: nil, local_mtime: 0
      await_upload: false, server_dirty: false
    }

  -- Record that the local scratch copy is in sync at this size/mtime.
  mark_synced: (rec, size, mtime) ->
    return rec unless rec
    rec.local_size = tonumber(size) or rec.local_size
    rec.local_mtime = tonumber(mtime) or 0
    rec

  -- Did the editor change the scratch copy since the last sync point? Size
  -- decides; with equal sizes a moved mtime (both sides known) decides too.
  local_changed: (rec, cur_size, cur_mtime) ->
    return false unless rec and rec.local_size != nil
    cur = tonumber(cur_size)
    return false unless cur
    return true if cur != rec.local_size
    m = tonumber(cur_mtime) or 0
    if rec.local_mtime and rec.local_mtime > 0 and m > 0
      return m != rec.local_mtime
    false

  -- Has the server copy changed since we opened it? A trustworthy mtime on
  -- both sides rules (even equal mtimes must agree on size: coarse clocks),
  -- otherwise fall back to a size comparison.
  server_changed: (rec, srv_size, srv_mtime) ->
    return true unless rec
    mt = tonumber(srv_mtime) or 0
    if rec.server_mtime and rec.server_mtime > 0 and mt > 0
      return true if mt != rec.server_mtime
      return (tonumber(srv_size) or 0) != (rec.server_size or 0)
    (tonumber(srv_size) or 0) != (rec.server_size or 0)

  -- Adopt a fresh listing row as the tracked server snapshot (used after our
  -- own upload moved the server mtime, and after a declined upload).
  resync: (rec, srv_size, srv_mtime) ->
    return rec unless rec
    rec.server_size = tonumber(srv_size) or rec.server_size
    rec.server_mtime = tonumber(srv_mtime) or rec.server_mtime
    rec.server_dirty = false
    rec

  prompt_text: (name, srv_size) ->
    extra = if srv_size then " (now #{fmt_size(srv_size)})" else ""
    " Server copy of '#{name}' changed since you opened it#{extra}. Upload your edit anyway? [y/N]"

  opened_text: (name) ->
    "Opened '#{name}' in the editor: save uploads it back (server changes ask first)"

  uploaded_text: (name) -> "Saved '#{name}' back to the server"

-- sftp-09: pure connection keepalive + auto-reconnect policy (unit-tested from
-- Rust via mlua; no pyro.* calls so they run anywhere). The plugin feeds every
-- dropped connection into record_failure and follows the returned decision:
-- retry through pyro.timer.after(delay_ms), or give up to the manual prompt.
recon_can_retry = (st) ->
  st ~= nil and not st.gave_up and st.attempts < st.max_attempts

-- Exponential backoff, floored to whole ms and capped: attempt 1 waits
-- base_ms, attempt n waits base * factor^(n-1) ms, never over max_delay_ms.
recon_delay_ms = (st, attempt) ->
  return 0 unless st
  n = math.floor(tonumber(attempt) or 0)
  return 0 if n <= 0
  d = st.base_ms
  i = 1
  while i < n and d < st.max_delay_ms
    d = d * st.factor
    i += 1
  math.min(st.max_delay_ms, d)

Reconnect =
  DEFAULT_MAX_ATTEMPTS: 3
  DEFAULT_BASE_MS: 1000
  DEFAULT_FACTOR: 2
  DEFAULT_MAX_DELAY_MS: 30000

  -- Fresh policy state. opts: { max_attempts, base_ms, factor, max_delay_ms }.
  new: (opts) ->
    opts = opts or {}
    max_attempts = math.max(0, math.floor(tonumber(opts.max_attempts) or 3))
    base = math.max(0, math.floor(tonumber(opts.base_ms) or 1000))
    factor = math.max(1, math.floor(tonumber(opts.factor) or 2))
    cap = math.max(base, math.floor(tonumber(opts.max_delay_ms) or 30000))
    { :max_attempts, base_ms: base, factor: factor, max_delay_ms: cap, attempts: 0, gave_up: false }

  -- A successful connection (or a manual r/F5 retry) clears the streak.
  reset: (st) ->
    return st unless st
    st.attempts = 0
    st.gave_up = false
    st

  can_retry: recon_can_retry

  delay_ms: recon_delay_ms

  -- One more dropped connection: returns
  --   { action: "retry",  attempt: n, max_attempts, delay_ms } or
  --   { action: "giveup", attempt: n, max_attempts, delay_ms = 0 }
  -- and advances the state ("giveup" is sticky until reset).
  record_failure: (st) ->
    unless st
      return { action: "giveup", attempt: 0, max_attempts: 0, delay_ms: 0 }
    if recon_can_retry st
      st.attempts += 1
      { action: "retry", attempt: st.attempts, max_attempts: st.max_attempts, delay_ms: recon_delay_ms(st, st.attempts) }
    else
      st.gave_up = true if st.attempts >= st.max_attempts
      { action: "giveup", attempt: st.attempts, max_attempts: st.max_attempts, delay_ms: 0 }

  -- Status line while an attempt is pending/in flight: "Reconnecting (2/3)...".
  status_text: (decision) ->
    return "Reconnecting..." unless decision
    "Reconnecting (#{decision.attempt}/#{decision.max_attempts})..."

  giveup_text: (decision) ->
    n = decision and decision.attempt or 0
    "Disconnected after #{n} reconnect attempt(s). Press r or F5 to reconnect."

-- sftp-10: pure Site Manager helpers (unit-tested from Rust via mlua).
-- Quick-connect string parsing, per-site last-used-directory tracking, and
-- the list ops behind Ctrl+K / Ctrl+D. No pyro.* calls here on purpose.
-- "base", else "base (2)", "base (3)", ... never colliding with a saved name.
-- (Top-level helper so Sites.duplicate can call it: moonscript locals the
-- module table, so a module cannot self-reference inside its own literal.)
sites_unique_name = (hosts, base) ->
  taken = (want) ->
    for _, h in ipairs hosts or {}
      return true if tostring(h.name) == want
    false
  name = base
  n = 1
  while taken(name)
    n += 1
    name = "#{base} (#{n})"
  name

Sites =
  -- Parse a quick-connect address:
  --   [proto://][user@]host[:port][/remote/dir]  (proto: sftp|ftp, default sftp)
  -- Bracketed IPv6 hosts work too ("sftp://bob@[::1]:2222/tmp").
  -- Returns entry {protocol, user, host, port, name, last_dir}, or nil + reason.
  parse_quick: (text) ->
    return nil, "nothing to connect to" unless text and tostring(text)\match "%S"
    s = tostring(text)\match "^%s*(.-)%s*$"
    return nil, "no whitespace allowed" if s\find "%s"
    proto = "sftp"
    if p = s\match "^(%a[%w%+%.%-]*)://"
      proto = p\lower!
      s = s\match "://(.*)$"
    unless proto == "sftp" or proto == "ftp"
      return nil, "unknown protocol '#{proto}' (use sftp or ftp)"
    authority, rem = s, ""
    if slash = s\find "/"
      authority = s\sub(1, slash - 1)
      rem = (s\sub(slash + 1)\gsub "/+$", "")
    user = ""
    if at = authority\find "@"
      user = authority\sub(1, at - 1)
      authority = authority\sub(at + 1)
      return nil, "missing user before @" if user == ""
    host = authority
    port_str = nil
    bracketed = false
    if host\sub(1, 1) == "["
      bracketed = true
      close = host\find "]"
      return nil, "unbalanced [ in host" unless close
      rest = host\sub(close + 1)
      if rest != ""
        return nil, "expected :port after ]" unless rest\sub(1, 1) == ":"
        port_str = rest\sub(2)
      host = host\sub(2, close - 1)
      return nil, "empty host" if host == ""
    else
      c1 = host\find ":"
      if c1
        return nil, "IPv6 host must be bracketed, e.g. [::1]:22" if host\find(":", c1 + 1)
        port_str = host\sub(c1 + 1)
        host = host\sub(1, c1 - 1)
    return nil, "host is required" if host == ""
    -- bare (non-IPv6) hosts are plain names/IPs: keep typos out early
    unless bracketed or host\sub(1, 1) == ":"
      return nil, "invalid host '#{host}'" unless host\match "^[%w%-%._%-]+$"
    port = if proto == "ftp" then 21 else 22
    unless port_str == nil or port_str == "" -- empty "host:" keeps the default port
      return nil, "port must be digits: '#{port_str}'" unless port_str\match "^%d+$"
      port = tonumber(port_str)
      return nil, "port out of range 1..65535" unless port >= 1 and port <= 65535
    {
      protocol: proto
      user: user
      host: host
      port: port
      name: host
      last_dir: rem != "" and "/#{rem}" or ""
    }

  -- Where a tab should land first: the remembered folder, else server default.
  start_dir: (site) ->
    if site and site.last_dir and site.last_dir != "" then site.last_dir else ""

  -- Record a freshly-listed directory on the site; true only when it changed.
  -- An empty dir never erases a remembered path.
  remember_dir: (site, dir) ->
    return false unless site
    d = if dir and dir != "" then dir else ""
    return false if d == "" or d == site.last_dir
    site.last_dir = d
    true

  -- Index of a saved site matching (protocol, host, port, user), or nil.
  find_site: (hosts, entry) ->
    return nil unless hosts and entry
    for idx, h in ipairs hosts
      if tostring(h.host) == tostring(entry.host)
        if (tonumber(h.port) or 0) == (tonumber(entry.port) or 0)
          if tostring(h.user or "") == tostring(entry.user or "")
            if (h.protocol or "sftp")\lower! == (entry.protocol or "sftp")\lower!
              return idx
    nil

  -- "base", else "base (2)", "base (3)", ... clash-free.
  unique_name: sites_unique_name

  -- Deep-copy site idx with a clash-free name, inserted right after it.
  duplicate: (hosts, idx) ->
    return nil, "no such site" unless hosts and hosts[idx]
    src = hosts[idx]
    copy = {
      name: sites_unique_name(hosts, tostring(src.name or src.host))
      protocol: src.protocol or "sftp"
      host: src.host
      port: tonumber(src.port) or (if (src.protocol or "sftp")\lower! == "ftp" then 21 else 22)
      user: src.user or ""
      password: src.password or ""
      identity_file: src.identity_file or ""
      last_dir: src.last_dir or ""
    }
    table.insert hosts, idx + 1, copy
    copy

  remove: (hosts, idx) ->
    return nil, "no such site" unless hosts and tonumber(idx) and hosts[idx]
    table.remove(hosts, idx)

-- ssh-10 cross-open: the SFTP side of the path-handoff contract (unit-tested
-- from Rust via mlua). Both bundled plugins share the main VM, so payloads
-- travel on pyro's event bus and are validated BEFORE they reach the other
-- plugin's UI:
--   "pyro.open_ssh_here"  {host, port, user, identity_file, name, dir}
--   "pyro.open_sftp_here" {host, port, user, identity_file, name, dir}
-- If the receiving plugin is still asleep (lazy activation), publish queues
-- the payload in the shared pyro._handoff mailbox; the sleeper drains it once
-- at load, so the handoff is applied the first time that plugin starts.
Handoff = {}

-- printable host-ish string: no spaces, no control chars, length-capped.
Handoff.valid_host = (h) ->
  return false unless type(h) == "string" and h != "" and #h <= 255
  for i = 1, #h
    b = h\byte(i)
    return false if b < 33 or b > 126
  true

-- absolute remote path with no control characters: the only shape a cd (or a
-- list_dir target on the other side) may ever be built from.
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

-- Connected SFTP session (its site entry) + the remote pane's folder ->
-- the payload the SSH plugin dials with. Garbage dirs travel as "" (open
-- without a cd) rather than poisoning the whole handoff.
Handoff.ssh_payload = (site, dir) ->
  return nil, "not on a remote site" unless type(site) == "table" and Handoff.valid_host site.host
  name = if site.name and site.name != "" then tostring(site.name) else site.host
  {
    host: site.host
    port: Handoff.clean_port(site.port) or 22
    user: tostring(site.user or "")
    identity_file: tostring(site.identity_file or "")
    name: name
    dir: if Handoff.valid_dir(dir) then dir else ""
  }

-- SSH tab's payload -> a site entry open_transfer_tab consumes directly.
-- The folder rides as last_dir, so sftp-10's Sites.start_dir lands the
-- remote pane there right after the connect (server default as fallback).
Handoff.sftp_site = (payload) ->
  return nil, "no handoff payload" unless type(payload) == "table"
  return nil, "handoff needs a host" unless Handoff.valid_host payload.host
  dir = payload.dir
  if dir != nil and dir != "" and not Handoff.valid_dir(dir)
    dir = ""
  {
    protocol: "sftp"
    host: payload.host
    port: Handoff.clean_port(payload.port) or 22
    user: tostring(payload.user or "")
    password: ""
    identity_file: tostring(payload.identity_file or "")
    name: if payload.name and payload.name != "" then tostring(payload.name) else payload.host
    last_dir: dir or ""
  }

-- Deliver a handoff: straight over the bus when the other plugin listens,
-- else into the shared mailbox (latest payload per topic wins - queued
-- handoffs never burst). Returns "sent" | "queued".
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

-- sftp-14: pure directory-comparison helpers behind the pane comparison
-- highlight (unit-tested from Rust via mlua; no pyro.* calls so they run
-- anywhere). One pane's rows are looked up in the OTHER pane by name:
--   missing  the opposite pane has no row with that name
--   type     a directory on one side, a plain file on the other
--   size     same kind, different byte size (contents certainly differ)
--   newer    same size, this side modified after its counterpart
--   older    same size, this side modified before its counterpart
--   match    present, same kind, same size (and mtime when both sides have one)
--   skip     ".."/"." or an empty row: never compared
-- A listing without mtime data (some servers) falls back to size alone, so a
-- missing timestamp never invents a newer/older difference.
Compare = {}

-- Statuses a real row can get, in report order ("skip" excluded).
Compare.STATUSES = { "match", "newer", "older", "size", "type", "missing" }

-- Index key for a name; opts.case_insensitive folds case (a Windows local pane
-- cannot tell "Readme" from "README"). nil becomes "" so lookups never error.
Compare.key = (name, opts) ->
  s = if name == nil then "" else tostring(name)
  if opts and opts.case_insensitive
    return s\lower!
  s

-- name => entry lookup for one listing. "."/".." never enter the index and a
-- duplicate name keeps its first occurrence.
Compare.index = (entries, opts) ->
  idx = {}
  if entries
    for e in *entries
      if e and e.name and e.name ~= ".." and e.name ~= "."
        k = Compare.key e.name, opts
        if idx[k] == nil
          idx[k] = e
  idx

-- status(entry, other_index, opts) -> "skip" | "missing" | "type" | "size" |
-- "newer" | "older" | "match" (see the header). A nil index (opposite pane
-- never listed / not connected yet) means "missing" for every real row.
Compare.status = (entry, other_index, opts) ->
  return "skip" unless entry and entry.name
  return "skip" if entry.name == ".." or entry.name == "."
  return "missing" unless other_index
  other = other_index[Compare.key entry.name, opts]
  return "missing" unless other
  a_dir = not not entry.is_dir
  return "type" if a_dir != (not not other.is_dir)
  return "match" if a_dir -- directories carry no comparable size/mtime here
  a_size = tonumber(entry.size) or 0
  b_size = tonumber(other.size) or 0
  return "size" if a_size != b_size
  a_mt = tonumber(entry.mtime) or 0
  b_mt = tonumber(other.mtime) or 0
  return "match" if a_mt == 0 or b_mt == 0 -- nothing comparable to go on
  if a_mt > b_mt
    return "newer"
  if a_mt < b_mt
    return "older"
  "match"

-- One-character row marker for a status; " " keeps the row untouched.
Compare.markers = {
  match: " "
  newer: ">"
  older: "<"
  size: "~"
  type: "?"
  missing: "!"
  skip: " "
}

Compare.marker = (status) ->
  m = Compare.markers[status]
  return m if m
  " "

-- Row colour per status. The pane still lets the cursor/selection colours win.
Compare.colors = {
  match: "\x1b[90m"       -- identical: dimmed, nothing to transfer
  newer: "\x1b[1;33m"     -- same size, newer here
  older: "\x1b[36m"       -- same size, older here
  size: "\x1b[1;35m"      -- size differs
  type: "\x1b[1;35m"      -- dir vs file
  missing: "\x1b[1;32m"   -- absent from the other pane
  skip: "\x1b[37m"
}

Compare.color = (status) ->
  c = Compare.colors[status]
  return c if c
  "\x1b[37m"

-- Key legend for the header bar while comparison is on.
Compare.legend = -> "!=only here ~=size >newer <older ?type"

-- Overwrite a rendered row's leading padding with its status marker. Width is
-- preserved exactly, because the marker takes the row's existing first column.
Compare.mark_line = (text, status) ->
  return text unless text
  m = Compare.marker status
  return text if m == " "
  m .. tostring(text)\sub(2)

-- Counts over one direction: { total, match, newer, older, size, type, missing }.
Compare.stats = (entries, other_index, opts) ->
  st = { total: 0, match: 0, newer: 0, older: 0, size: 0, type: 0, missing: 0 }
  if entries
    for e in *entries
      s = Compare.status e, other_index, opts
      unless s == "skip"
        st.total += 1
        st[s] += 1
  st

-- "Compare: same 3  size 2  newer 1  only local 1  only remote 0" (zero
-- categories except `same` drop out). `a`/`b` are the per-direction stats.
Compare.summary = (a, b, opts) ->
  opts = opts or {}
  la = opts.a_label or "local"
  lb = opts.b_label or "remote"
  unless a and (a.total or 0) > 0
    return "Compare: nothing to compare"
  parts = { "same #{a.match or 0}" }
  for k in *{ "newer", "older", "size", "type" }
    n = a[k] or 0
    if n > 0
      table.insert parts, "#{k} #{n}"
  table.insert parts, "only #{la} #{a.missing or 0}"
  if b
    table.insert parts, "only #{lb} #{b.missing or 0}"
  "Compare: " .. table.concat(parts, "  ")

-- Dual-pane Tab Session Runner
open_transfer_tab = (entry) ->
  return unless entry and entry.host and entry.host ~= ""
  label = if entry.name and entry.name ~= "" then entry.name else entry.host
  proto = entry.protocol or "sftp"
  -- sftp-10: a quick-connect entry is ephemeral; only a site that lives in
  -- ui.hosts gets its remembered folder written back to the config file.
  persist_site = false
  for h in *ui.hosts
    if h == entry
      persist_site = true
      break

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
    local_model: SelectionModel.new!
    remote_cwd: "/"
    remote_entries: {}
    remote_sel: 1
    remote_scroll: 1
    remote_model: SelectionModel.new!
    sort_col: "name"
    sort_desc: false
    local_all: {} -- sftp-11: full sorted listing; *_entries is its filtered view
    remote_all: {}
    filter_local: "" -- sftp-11: per-pane filter-as-you-type pattern ('/ to edit)
    filter_remote: ""
    show_hidden: false -- sftp-11: Ctrl+H hidden-file toggle (both panes)
    filter_pane: nil -- pane the "/" filter prompt edits
    prompt_mode: nil -- nil | "mkdir" | "rename" | "goto_*" | "confirm_*" | "confirm_resume" | "overwrite" | "filter"
    prompt_text: ""
    rename_from: ""
    confirm_pairs: nil -- pending bulk transfer: list of {name, src, dest, size}
    confirm_text: nil -- exact prompt shown while awaiting [y/N]
    overwrite: OverwritePolicy.new_state! -- .apply_all = remembered policy
    pending_xfer: nil -- { mode, item } awaiting an overwrite-policy choice
    resume_pending: nil -- sftp-08: { mode, item, out, dest, decision, offset } awaiting [y:Resume r:Restart]
    xfer_todo: nil -- confirmed items not yet dispatched: { mode, items, i }
    rename_isdir: nil
    op_pane: nil -- pane a delete/chmod applies to
    op_items: nil -- entries {name, size, is_dir} a pending delete/chmod applies to
    scan: nil -- staged remote-tree scan for a download: { picked, dirs, i, trees }
    remote_collect: nil -- RecursePlan collector of the dir currently being scanned
    queue: TransferQueue.new!
    queue_view: false
    queue_sel: 1
    queue_scroll: 1
    tlog: TransferLog.new! -- sftp-13: timestamped transfer event log
    compare_on: false -- sftp-14: highlight how the two dirs differ
    cmp_index: nil -- sftp-14: cached pane name=>entry indexes (see cmp_index())
    cmp_stats: nil -- sftp-14: cached comparison counts for the pane footers
    log_view: false
    log_sel: 1
    log_scroll: 1
    recon: Reconnect.new! -- sftp-09: pure retry/backoff policy state
    recon_timer: nil -- pending pyro.timer.after id for the next attempt
    keep_timer: nil -- repeating keepalive tick (pyro.timer.every)
    keep_pending: false -- a keepalive list_dir is in flight (refresh silently)
    was_connected: false -- auto-reconnect only arms after a real connection
    pending_initial: false -- sftp-10: first listing targets the remembered folder
    default_cwd: "/" -- sftp-10: server default, for the remembered-dir fallback
    user_closed: false -- tab closed by the user: never auto-reconnect
    edit_files: {} -- sftp-12: local_path -> RemoteEdit record of tracked edits
    edit_pending: nil -- sftp-12: record whose fetch-to-open is in the queue
    edit_check: nil -- sftp-12: record awaiting a fresh listing for the server check
    edit_prompt: nil -- sftp-12: record held behind the confirm_edit_upload prompt
    edit_timer: nil -- sftp-12: save-poll timer id (pyro.timer.every)
    status: "Connecting to #{proto}://#{entry.host}..."

  -- Queue plumbing: every get/put goes through the queue and one pump.
  pump_queue = ->
    return if sess.queue.active_id or not sess.xfer_id
    it = TransferQueue.start_next sess.queue
    return unless it
    -- sftp-08: a queued item may carry resume_from (partial copy confirmed).
    if it.kind == "download"
      sess.status = if it.resume_from and it.resume_from > 0
        Resume.status_text it.name, { action: "resume", offset: it.resume_from, percent: Resume.percent(it.resume_from, it.size) }, it.size
      else
        "[queue ##{it.id}] Downloading #{it.name} -> #{it.dest}..."
      pyro.sftp.get sess.xfer_id, it.src, it.dest, it.resume_from
    else
      sess.status = if it.resume_from and it.resume_from > 0
        Resume.status_text it.name, { action: "resume", offset: it.resume_from, percent: Resume.percent(it.resume_from, it.size) }, it.size
      else
        "[queue ##{it.id}] Uploading #{it.name} -> #{it.dest}..."
      pyro.sftp.put sess.xfer_id, it.src, it.dest, it.resume_from

  -- sftp-13: every queue transition lands in the timestamped transfer log;
  -- while the log panel is open the cursor follows the newest line.
  log_transfer = (status, spec) ->
    TransferLog.record sess.tlog, {
      time: os.time!, kind: spec.kind, name: spec.name, size: spec.size, :status, error: spec.error
    }
    sess.log_sel = #sess.tlog.entries if sess.log_view
    nil

  enqueue_transfer = (kind, name, src, dest, size, resume_from) ->
    it = TransferQueue.enqueue sess.queue, { :kind, :name, :src, :dest, size: size or 0, resume_from: resume_from }
    log_transfer "queued", { :kind, :name, size: it.size }
    sess.queue_sel = #sess.queue.items
    pump_queue!

  -- Overwrite-policy target lookups (sftp-03): upload writes into the remote pane,
  -- download into the local pane. Defined before draw_tab, which uses target_dir.
  -- sftp-03: lookups run against the FULL listings (sftp-11): an overwrite or
  -- a name clash counts even when the target is filtered out of the view.
  target_list = (mode) ->
    if mode == "upload" then sess.remote_all else sess.local_all

  target_dir = (mode) ->
    if mode == "upload" then sess.remote_cwd else sess.local_cwd

  -- "Apply to all" lives until the directory changes; a refresh of the same
  -- directory while a confirmed bulk transfer is still dispatching must not drop it.
  reset_apply_all = (moved) ->
    OverwritePolicy.reset_state sess.overwrite if moved or not sess.xfer_todo

  -- sftp-11: rebuild a pane's displayed list from its full sorted listing with
  -- the current filter + hidden toggle; the cursor is only clamped here, and
  -- callers that reset the cursor (dir change) do so afterwards.
  apply_view = (pane) ->
    if pane == "local"
      sess.local_entries = PaneFilter.apply sess.local_all, { pattern: sess.filter_local, show_hidden: sess.show_hidden }
      n = #sess.local_entries
      sess.local_sel = math.max 1, math.min sess.local_sel, n
      sess.local_scroll = math.max 1, math.min sess.local_scroll, math.max 1, n
    else
      sess.remote_entries = PaneFilter.apply sess.remote_all, { pattern: sess.filter_remote, show_hidden: sess.show_hidden }
      n = #sess.remote_entries
      sess.remote_sel = math.max 1, math.min sess.remote_sel, n
      sess.remote_scroll = math.max 1, math.min sess.remote_scroll, math.max 1, n

  -- The filter/hidden status line for a pane, or nil when nothing is active.
  pane_status = (pane) ->
    shown = if pane == "local" then #sess.local_entries else #sess.remote_entries
    total = if pane == "local" then #sess.local_all else #sess.remote_all
    pattern = if pane == "local" then sess.filter_local else sess.filter_remote
    PaneFilter.status_text { :pattern, show_hidden: sess.show_hidden, :shown, :total }

  -- sftp-14: name=>entry index of a pane's FULL listing. A twin that is filtered
  -- out of the view (sftp-11) is still the same file, so comparison never uses
  -- the filtered list. Cached per listing table: a refresh replaces the table,
  -- which rebuilds the index by itself.
  cmp_index = (pane) ->
    list = if pane == "local" then sess.local_all else sess.remote_all
    sess.cmp_index = sess.cmp_index or {}
    c = sess.cmp_index[pane]
    unless c and c.list == list
      c = { :list, index: Compare.index list }
      sess.cmp_index[pane] = c
    c.index

  -- Comparison counts for the visible rows of both panes, cached until either
  -- full listing or either displayed view changes (all four are table refs).
  cmp_stats = ->
    la, ll = sess.local_all, sess.local_entries
    ra, rl = sess.remote_all, sess.remote_entries
    c = sess.cmp_stats
    if c and c.lall == la and c.llist == ll and c.rall == ra and c.rlist == rl
      return c
    stats = Compare.stats ll, cmp_index "remote"
    rstats = Compare.stats rl, cmp_index "local"
    sess.cmp_stats = {
      lall: la, llist: ll, rall: ra, rlist: rl, :stats, :rstats
      text: Compare.summary stats, rstats
    }

  load_local = (dir) ->
    res = pyro.fs.list_dir dir
    return unless res and res.ok
    moved = (res.path or dir) ~= sess.local_cwd
    sess.local_cwd = res.path or dir
    list = {}
    par = pyro.fs.parent sess.local_cwd
    if par
      table.insert list, { name: "..", is_dir: true, size: 0 }
    for e in *(res.entries or {})
      table.insert list, e
    sess.local_all = psort.sort_entries list, sess.sort_col, sess.sort_desc
    apply_view "local"
    SelectionModel.dir_changed sess.local_model
    sess.local_sel = 1
    sess.local_scroll = 1
    reset_apply_all moved

  -- Executes a command table produced by fops.plan (remote ops settle via events).
  run_op = (cmd) ->
    return false unless cmd
    if cmd.api == "sftp"
      return false unless sess.xfer_id
      if cmd.fn == "remove"
        sess.status = "Removing #{cmd.path}..."
        pyro.sftp.remove sess.xfer_id, cmd.path, cmd.is_dir
      elseif cmd.fn == "rename"
        sess.status = "Renaming -> #{cmd.to}..."
        pyro.sftp.rename sess.xfer_id, cmd.from, cmd.to
      elseif cmd.fn == "mkdir"
        sess.status = "Creating #{cmd.path}..."
        pyro.sftp.mkdir sess.xfer_id, cmd.path
      elseif cmd.fn == "chmod"
        sess.status = "chmod #{fops.mode_text(cmd.mode)} #{cmd.path}..."
        pyro.sftp.chmod sess.xfer_id, cmd.path, cmd.mode
      else
        return false
    else
      local ok, err
      if cmd.fn == "remove"
        ok, err = pyro.fs.remove(cmd.path, cmd.is_dir)
      elseif cmd.fn == "rename"
        ok, err = pyro.fs.rename(cmd.from, cmd.to)
      elseif cmd.fn == "mkdir"
        ok, err = pyro.fs.mkdir(cmd.path)
      elseif cmd.fn == "chmod"
        ok, err = pyro.fs.chmod(cmd.path, cmd.mode)
      else
        ok, err = false, "unsupported op"
      target = cmd.path or cmd.from
      if ok
        sess.status = "OK: #{cmd.fn} #{target}"
        load_local sess.local_cwd
      else
        sess.status = "Error (#{cmd.fn}): #{tostring err}"
    true

  confirm_prompt = ->
    cx = sess.confirm_xfer
    return "" unless cx
    up = sess.prompt_mode == "confirm_upload"
    dir_word = if up then "upload" else "download"
    ct = Resume.confirm_text(cx.name, cx.decision, cx.source_size, dir_word)
    return ct if ct
    if up
      " Upload '#{cx.name}' -> remote? (Enter/y:Upload  Esc/n:Cancel)"
    else
      " Download '#{cx.name}' -> local? (Enter/y:Download  Esc/n:Cancel)"

  draw_tab = ->
    return unless sess.term_id
    cols = math.max sess.cols, 60
    rows = math.max sess.rows, 14
    half = math.floor cols / 2
    list_h = rows - 7 -- header, titles, column header, selection footer, status
    buf = { "\x1b[?25l\x1b[H" }

    -- Transfer Queue view (sftp-04): replaces the panes while open.
    if sess.queue_view
      hdr = " [#{proto\upper!}] #{label} (#{entry.host}:#{entry.port}) | Transfer Queue  Up/Dn:Sel x:Cancel c:CancelAll t:Retry q:Back "
      table.insert buf, "\x1b[1;37;44m" .. pad_right(hdr, cols) .. "\x1b[0m\r\n"
      st = TransferQueue.stats sess.queue
      bar = " queued #{st.c.queued}  active #{st.c.active}  done #{st.c.done}  failed #{st.c.failed}  cancelled #{st.c.cancelled}  |  total #{TransferQueue.fmt_bytes st.finished}/#{TransferQueue.fmt_bytes st.total} (#{st.pct}%)"
      table.insert buf, "\x1b[1;36m" .. pad_right(bar, cols) .. "\x1b[0m\r\n"
      n = #sess.queue.items
      sess.queue_sel = 1 if sess.queue_sel < 1
      sess.queue_sel = math.max 1, n if sess.queue_sel > n
      if sess.queue_sel < sess.queue_scroll
        sess.queue_scroll = sess.queue_sel
      elseif sess.queue_sel >= sess.queue_scroll + list_h
        sess.queue_scroll = sess.queue_sel - list_h + 1
      for i = 0, list_h - 1
        li = sess.queue_scroll + i
        it = sess.queue.items[li]
        if it
          txt = pad_right(" " .. TransferQueue.line_text(sess.queue, it), cols - 1)
          col = if li == sess.queue_sel
            "\x1b[30;46m"
          elseif it.state == "done"
            "\x1b[32m"
          elseif it.state == "failed"
            "\x1b[31m"
          elseif it.state == "active"
            "\x1b[1;33m"
          elseif it.state == "cancelled"
            "\x1b[90m"
          else
            "\x1b[37m"
          table.insert buf, "#{col}#{txt}\x1b[0m\r\n"
        else
          table.insert buf, string.rep(" ", cols - 1) .. "\x1b[K\r\n"
      table.insert buf, "\x1b[36m" .. string.rep("-", cols) .. "\x1b[0m\r\n"
      table.insert buf, "\x1b[1;32m" .. pad_right(" #{sess.status}", cols) .. "\x1b[0m\x1b[K"
      pyro.term.write sess.term_id, table.concat(buf)
      return

    -- Transfer Log view (sftp-13): timestamped events, failed lines show reason.
    if sess.log_view
      hdr = " [#{proto\upper!}] #{label} (#{entry.host}:#{entry.port}) | Transfer Log  Up/Dn:Scroll c:Clear l:Back "
      table.insert buf, "\x1b[1;37;44m" .. pad_right(hdr, cols) .. "\x1b[0m\r\n"
      table.insert buf, "\x1b[1;36m" .. pad_right(" " .. TransferLog.summary(sess.tlog), cols) .. "\x1b[0m\r\n"
      n = #sess.tlog.entries
      sess.log_sel = 1 if sess.log_sel < 1
      sess.log_sel = math.max 1, n if sess.log_sel > n
      if sess.log_sel < sess.log_scroll
        sess.log_scroll = sess.log_sel
      elseif sess.log_sel >= sess.log_scroll + list_h
        sess.log_scroll = sess.log_sel - list_h + 1
      for i = 0, list_h - 1
        li = sess.log_scroll + i
        e = sess.tlog.entries[li]
        if e
          txt = pad_right(" " .. TransferLog.line_text(e), cols - 1)
          col = if li == sess.log_sel
            "\x1b[30;46m"
          elseif e.status == "failed"
            "\x1b[31m"
          elseif e.status == "done"
            "\x1b[32m"
          elseif e.status == "cancelled"
            "\x1b[90m"
          else
            "\x1b[37m"
          table.insert buf, "#{col}#{txt}\x1b[0m\r\n"
        else
          table.insert buf, string.rep(" ", cols - 1) .. "\x1b[K\r\n"
      table.insert buf, "\x1b[36m" .. string.rep("-", cols) .. "\x1b[0m\r\n"
      empty_note = if n == 0 then "No transfers logged yet. " else ""
      table.insert buf, "\x1b[1;32m" .. pad_right(" #{empty_note}#{sess.status}", cols) .. "\x1b[0m\x1b[K"
      pyro.term.write sess.term_id, table.concat(buf)
      return

    -- Header bar
    hdr = " [#{proto\upper!}] #{label} (#{entry.host}:#{entry.port}) | Tab:Pane u:Up d:Dn g:Go o:Open e:Edit m:Mkdir F2/f:Ren c:ChMod Del:Rm r:Ref n/s/t/p:Sort Spc/Ctrl+T:Sel Ctrl+A:All q:Queue l:Log /:Filt ^H:Hid =:Cmp "
    if sess.compare_on
      -- sftp-14: keep the marker legend visible while comparing.
      hdr ..= " [#{Compare.legend!}] "
    if sess.overwrite.apply_all
      hdr ..= " [OvrPolicy: #{OverwritePolicy.label sess.overwrite.apply_all} for all] "
    table.insert buf, "\x1b[1;37;44m" .. pad_right(hdr, cols) .. "\x1b[0m\r\n"

    -- Pane titles
    l_style = if sess.active_pane == "local" then "\x1b[1;33;44m" else "\x1b[37;40m"
    r_style = if sess.active_pane == "remote" then "\x1b[1;33;44m" else "\x1b[37;40m"
    -- sftp-11: a pane with an active filter or the hidden toggle shows it.
    l_badge = PaneFilter.badge { pattern: sess.filter_local, show_hidden: sess.show_hidden }
    r_badge = PaneFilter.badge { pattern: sess.filter_remote, show_hidden: sess.show_hidden }
    l_hdr = pad_right((" LOCAL: #{sess.local_cwd}" .. l_badge), half - 1)
    r_hdr = pad_right((" REMOTE: #{sess.remote_cwd}" .. r_badge), cols - half)
    table.insert buf, "#{l_style}#{l_hdr}\x1b[0m|#{r_style}#{r_hdr}\x1b[0m\r\n"

    -- Column header (sftp-07): ^/v marks the active sort column.
    chdr = psort.col_header sess.sort_col, sess.sort_desc
    table.insert buf, "\x1b[1;36m" .. pad_right(chdr, half - 1) .. "\x1b[0m|" .. "\x1b[1;36m" .. pad_right(chdr, cols - half) .. "\x1b[0m\x1b[K\r\n"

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
    l_opts = { has_mod: psort.any(sess.local_entries, "mtime"), has_perms: psort.any(sess.local_entries, "perms") }
    r_opts = { has_mod: psort.any(sess.remote_entries, "mtime"), has_perms: psort.any(sess.remote_entries, "perms") }
    -- sftp-14: rows are compared against the OPPOSITE pane's full listing, so a
    -- filtered-out twin still counts as "the file is already there".
    l_ref = nil -- sftp-14: opposite-pane lookup for local rows
    r_ref = nil -- sftp-14: opposite-pane lookup for remote rows
    if sess.compare_on
      l_ref = cmp_index "remote" -- lookup for local rows
      r_ref = cmp_index "local"  -- lookup for remote rows
    for i = 0, list_h - 1
      li = sess.local_scroll + i
      ri = sess.remote_scroll + i
      le = sess.local_entries[li]
      re = sess.remote_entries[ri]

      l_txt = if le
        pad_right psort.line(le, half - 1, l_opts), half - 1
      else
        blank_l

      r_txt = if re
        pad_right psort.line(re, cols - half, r_opts), cols - half
      else
        blank_r

      -- sftp-14: status of each row against the other dir; the marker replaces the
      -- row's leading space, so the columns never shift.
      l_st = if l_ref and le then Compare.status(le, l_ref)
      r_st = if r_ref and re then Compare.status(re, r_ref)
      l_txt = Compare.mark_line(l_txt, l_st) if l_st
      r_txt = Compare.mark_line(r_txt, r_st) if r_st

      l_col = if li == sess.local_sel
        if sess.active_pane == "local" then "\x1b[30;46m" else "\x1b[37;44m"
      elseif le and SelectionModel.has sess.local_model, li
        "\x1b[30;43m"
      elseif l_st and l_st != "skip"
        Compare.color l_st
      elseif le and le.is_dir
        "\x1b[33m"
      else
        "\x1b[37m"

      r_col = if ri == sess.remote_sel
        if sess.active_pane == "remote" then "\x1b[30;46m" else "\x1b[37;44m"
      elseif re and SelectionModel.has sess.remote_model, ri
        "\x1b[30;43m"
      elseif r_st and r_st != "skip"
        Compare.color r_st
      elseif re and re.is_dir
        "\x1b[33m"
      else
        "\x1b[37m"

      table.insert buf, "#{l_col}#{l_txt}\x1b[0m|#{r_col}#{r_txt}\x1b[0m\r\n"

    -- Per-pane footer: selection count + total selected size. While comparing
    -- (sftp-14) an empty selection reports how this pane differs from the other.
    cstats = if sess.compare_on then cmp_stats!
    pane_footer = (pane) ->
      model = if pane == "local" then sess.local_model else sess.remote_model
      entries = if pane == "local" then sess.local_entries else sess.remote_entries
      if cstats and SelectionModel.count_selected(model) == 0
        st = if pane == "local" then cstats.stats else cstats.rstats
        return Compare.summary st, nil, { a_label: pane }
      SelectionModel.footer model, entries
    l_foot = pad_right(pane_footer("local"), half - 1)
    r_foot = pad_right(pane_footer("remote"), cols - half)
    table.insert buf, "\x1b[36m#{l_foot}|#{r_foot}\x1b[0m\r\n"
    del_txt = if sess.prompt_mode == "confirm_delete" and sess.op_items
      dcwd = if sess.op_pane == "local" then sess.local_cwd else sess.remote_cwd
      fops.confirm_text "delete", sess.op_pane, dcwd, sess.op_items
    bot_line = if sess.prompt_mode == "confirm_delete"
      " #{del_txt or 'Delete selected item(s)? [y/N]'}  (Enter/y:Delete  Esc/n:Cancel)"
    elseif sess.prompt_mode == "chmod" or sess.prompt_mode == "chmod_local"
      n_items = sess.op_items and #sess.op_items or 0
      what = if n_items == 1 then "'#{sess.op_items[1].name}'" else "#{n_items} items"
      " chmod #{what} octal 000-777: #{sess.prompt_text}_   (Enter:Apply  Esc:Cancel)"
    elseif sess.prompt_mode == "mkdir_local"
      " New Local Dir: #{sess.prompt_text}_   (Enter:Create  Esc:Cancel)"
    elseif sess.prompt_mode == "mkdir"
      " New Remote Dir: #{sess.prompt_text}_   (Enter:Create  Esc:Cancel)"
    elseif sess.prompt_mode == "rename" or sess.prompt_mode == "rename_local"
      " Rename '#{sess.rename_from}' -> #{sess.prompt_text}_   (Enter:Apply  Esc:Cancel)"
    elseif sess.prompt_mode == "goto_local"
      " Go to Local Path: #{sess.prompt_text}_   (Enter:Open  Esc:Cancel)"
    elseif sess.prompt_mode == "goto_remote"
      " Go to Remote Path: #{sess.prompt_text}_   (Enter:Open  Esc:Cancel)"
    elseif sess.prompt_mode == "filter"
      fp = sess.filter_pane or sess.active_pane
      fpu = if fp == "local" then "LOCAL" else "REMOTE"
      " Filter #{fpu} pane: #{sess.prompt_text}_   (filters live  Enter:Keep  Esc:Clear)"
    elseif sess.prompt_mode == "overwrite"
      px = sess.pending_xfer
      ow_txt = OverwritePolicy.prompt_text {
        name: px and px.item.name
        target: target_dir(px and px.mode or "upload")
        src_size: px and px.item.size
        dst_size: px and px.dst_size
      }
      " #{ow_txt}  (Upper:apply to all  Esc/n:Cancel)"
    elseif sess.prompt_mode == "confirm_resume"
      -- sftp-08: partial copy found on the target; exact prompt set by start_transfer.
      "#{sess.confirm_text or ' Resume partial copy? [y:Resume r:Restart Esc/n:Cancel]'}"
    elseif sess.prompt_mode == "confirm_edit_upload"
      -- sftp-12: server copy moved while our editor session was open.
      " #{sess.confirm_text or ' Server copy changed since you opened it. Upload your edit anyway? [y/N]'}   (Enter/y:Upload  Esc/n:Keep server copy)"
    elseif sess.prompt_mode == "confirm_upload" or sess.prompt_mode == "confirm_download"
      " #{sess.confirm_text or 'Confirm transfer? [y/N]'}   (Enter/y:Yes  Esc/n:No)"
    else
      qline = TransferQueue.summary_text sess.queue
      if #sess.queue.items > 0
        " #{sess.status}  |  #{qline}"
      else
        " #{sess.status}"
    table.insert buf, "\x1b[1;32m" .. pad_right(bot_line, cols) .. "\x1b[0m\x1b[K"
    pyro.term.write sess.term_id, table.concat(buf)

  load_local sess.local_cwd

  -- Entries a bulk action applies to: the pane's selection (index order, ".."
  -- excluded) or, when nothing is selected, just the cursor row.
  targets_of = (entries, model, cursor) ->
    out = {}
    if SelectionModel.count_selected(model) > 0
      idxs = [i for i in pairs model.sel]
      table.sort idxs
      for i in *idxs
        e = entries[i]
        table.insert out, e if e and e.name ~= ".."
    else
      e = entries[cursor]
      table.insert out, e if e and e.name ~= ".."
    out

  -- Overwrite policy plumbing (sftp-03). `mode` is "upload" (target = remote
  -- pane) or "download" (target = local pane); `item` is a BulkTransfer plan
  -- entry {name, src, dest, size}.
  find_target = (mode, name) ->
    for e in *(target_list mode)
      return e if e and e.name == name
    nil

  taken_names = (mode) ->
    names = {}
    for e in *(target_list mode)
      if e and e.name and e.name ~= ".."
        table.insert names, e.name
    names

  -- Destination path with its last component replaced (rename policy).
  renamed_dest = (dest, out_name) ->
    dir = dest\match "^(.*[/\\])[^/\\]*$"
    (dir or "") .. out_name

  -- Every accepted transfer goes through the sftp-04 queue (one active at a time).
  -- sftp-08: when the destination is a strictly-partial copy of this file, defer
  -- the enqueue behind a [y:Resume r:Restart] prompt and return true (item held
  -- out of the pump_transfers drain until answered). A byte-complete target is
  -- *not* re-prompted here: the sftp-03 overwrite policy already ruled on the
  -- existing file, and re-copying same-size data is what "overwrite" means.
  start_transfer = (mode, item, out_name) ->
    out = out_name or item.name
    dst = if out == item.name then item.dest else renamed_dest item.dest, out
    unless item.nested or out ~= item.name
      tgt = find_target mode, item.name
      if tgt and not tgt.is_dir
        dec = Resume.decide item.size, tgt.size
        if dec.action == "resume"
          sess.prompt_mode = "confirm_resume"
          sess.confirm_text = Resume.confirm_text item.name, dec, item.size, mode
          sess.resume_pending = {
            :mode, :item, out, dest: dst, :dec, offset: dec.offset
          }
          return true
    enqueue_transfer mode, out, item.src, dst, item.size
    false

  -- Consult the policy for one item, then transfer or open the conflict prompt.
  -- Returns true when the prompt was opened (item deferred). Items that live in
  -- sub-directories (item.nested) have no listing to compare with: they count as
  -- a potential conflict (item.maybe_exists) only when their top-level directory
  -- already exists at the target.
  request_transfer = (mode, item) ->
    tgt = if item.nested then nil else find_target mode, item.name
    dec = OverwritePolicy.resolve sess.overwrite, {
      name: item.name
      exists: if item.nested then item.maybe_exists == true else tgt != nil
      src_size: item.size
      dst_size: tgt and tgt.size
      taken: taken_names mode
    }
    if dec.action == "ask"
      sess.pending_xfer = { mode: mode, item: item, dst_size: tgt and tgt.size }
      sess.prompt_mode = "overwrite"
      return true
    if dec.action == "skip"
      sess.status = "Skipped #{item.name}: already in #{target_dir mode} (#{dec.reason})"
      return false
    if start_transfer mode, item, dec.name
      return true
    false

  -- Dispatch confirmed items one by one; stops at the first conflict prompt and
  -- resumes from there once the user has answered.
  pump_transfers = ->
    -- A resume/overwrite prompt holds the drain until it is answered.
    return if sess.prompt_mode == "confirm_resume"
    todo = sess.xfer_todo
    return unless todo
    while todo.i <= #todo.items
      item = todo.items[todo.i]
      todo.i += 1
      if item.op == "mkdir"
        -- Directory ops of a recursive plan run immediately, parent before child;
        -- an already-existing directory just reports an error and is harmless.
        if todo.mode == "upload"
          pyro.sftp.mkdir sess.xfer_id, item.dest if sess.xfer_id
        elseif pyro.fs.mkdir
          pyro.fs.mkdir item.dest
      elseif request_transfer todo.mode, item
        return
    sess.xfer_todo = nil

  apply_conflict_key = (key) ->
    pol = OverwritePolicy.key_policy key
    if pol
      if OverwritePolicy.is_apply_all key
        OverwritePolicy.remember sess.overwrite, pol
      px = sess.pending_xfer
      sess.pending_xfer = nil
      sess.prompt_mode = nil
      if px
        dec = OverwritePolicy.decide {
          policy: pol
          name: px.item.name
          exists: true
          src_size: px.item.size
          dst_size: px.dst_size
          taken: taken_names px.mode
        }
        if dec.action == "skip"
          sess.status = "Skipped #{px.item.name}: already in #{target_dir px.mode} (#{dec.reason})"
        else
          start_transfer px.mode, px.item, dec.name
          if dec.name and dec.name ~= px.item.name
            sess.status = "#{sess.status} (saved as #{dec.name})"
      pump_transfers!
    elseif key == "n" or key == "N" or key == "\x1b"
      sess.pending_xfer = nil
      sess.xfer_todo = nil
      sess.prompt_mode = nil
      sess.status = "Transfer cancelled."

  -- Arm a bulk transfer prompt. Nothing starts until an explicit yes. `ops` is a
  -- plan from make_ops: "copy" items, plus "mkdir" ops when directories are in it.
  open_confirm = (mode, verb, ops, target) ->
    st = RecursePlan.stats ops
    if st.files == 0 and st.dirs == 0
      sess.status = "Nothing to transfer."
    else
      sess.prompt_mode = mode
      sess.confirm_pairs = ops
      -- One counted prompt for everything: files only -> sftp-02 wording, with
      -- directories in the selection -> sftp-05 "N files in M dirs" wording.
      sess.confirm_text = if st.dirs > 0
        RecursePlan.confirm_text verb, ops, target
      else
        BulkTransfer.confirm_text verb, ops, target

  -- Turn the picked entries (+ collected trees for the directories among them)
  -- into one ordered op list: plain files first, then each directory as
  -- mkdir-top-down + copies (RecursePlan.build). `trees` maps dir name -> tree.
  make_ops = (mode, picked, trees) ->
    src_cwd, dest_cwd, join_src, join_dest = if mode == "upload"
      sess.local_cwd, sess.remote_cwd, pyro.fs.join, join_remote
    else
      sess.remote_cwd, sess.local_cwd, join_remote, pyro.fs.join
    ops = {}
    files = [e for e in *picked when not e.is_dir]
    for it in *BulkTransfer.plan_pairs(files, src_cwd, dest_cwd, join_src, join_dest)
      it.op = "copy"
      table.insert ops, it
    for e in *picked
      tree = e.is_dir and e.name ~= ".." and trees and trees[e.name]
      if tree
        exists = find_target(mode, e.name) ~= nil
        for op in *RecursePlan.build(tree, src_cwd, dest_cwd, join_src, join_dest)
          op.nested = true
          op.maybe_exists = exists
          table.insert ops, op
    ops

  plan_ready = (mode, picked, trees) ->
    ops = make_ops mode, picked, trees
    if mode == "upload"
      open_confirm "confirm_upload", "Upload", ops, sess.remote_cwd
    else
      open_confirm "confirm_download", "Download", ops, sess.local_cwd

  -- Entry point for u / d / Enter-on-file: plan the picked entries, then confirm.
  cancel_scan = ->
    sess.scan = nil
    sess.remote_collect = nil

  -- Remote-tree scan pump (sftp-05b): ask the collector for the next dir to list;
  -- when a tree is complete move to the next selected dir, and when all are in,
  -- plan the download ops and show the one counted [y/N] prompt. Called from
  -- start_plan (kickoff) and every dir_listed event the collector accepts.
  begin_dir_scan = ->
    sc = sess.scan
    d = sc.dirs[sc.i]
    sess.remote_collect = RecursePlan.new_collector d.name, join_remote(sc.remote_cwd, d.name), {}

  pump_remote_scan = ->
    c = sess.remote_collect
    sc = sess.scan
    return unless c and sc
    if c.done!
      sc.trees[c.root_name] = c.tree!
      sc.i += 1
      if sc.dirs[sc.i]
        begin_dir_scan!
        return pump_remote_scan!
      cancel_scan!
      plan_ready "download", sc.picked, sc.trees
    else
      sess.status = "Scanning #{c.root_name}/ (#{c.scanned!} scanned, #{c.pending!} to go; Esc cancels)..."
      ok = pyro.sftp.list_dir sess.xfer_id, c.next_path!
      unless ok
        cancel_scan!
        sess.status = "Scan interrupted: #{c.root_name}/"
    draw_tab!

  start_plan = (mode, picked) ->
    return unless sess.xfer_id
    trees = {}
    if mode == "upload"
      list_fn = (path) ->
        res = pyro.fs.list_dir path
        if res and res.ok then (res.entries or {}) else {}
      for e in *picked
        if e.is_dir and e.name ~= ".."
          trees[e.name] = RecursePlan.collect_tree e.name, pyro.fs.join(sess.local_cwd, e.name), list_fn, pyro.fs.join, {}
    elseif sess.remote_collect
      return -- a scan is already running
    else
      -- Remote trees need event-driven list_dir: stage the scan dir by dir, then
      -- plan_ready runs from pump_remote_scan once every tree is in.
      dirs = [e for e in *picked when e.is_dir and e.name ~= ".."]
      if #dirs > 0
        sess.scan = { picked: picked, dirs: dirs, i: 1, trees: {}, remote_cwd: sess.remote_cwd }
        begin_dir_scan!
        pump_remote_scan!
        return
    plan_ready mode, picked, trees

  -- sftp-09: keepalive + auto-reconnect timers. A keepalive tick is a cheap
  -- list_dir of the current dir: it keeps the FTP/SFTP control channel busy
  -- so idle-timeout servers do not drop it, and only fires while idle so it
  -- never queues behind (or delays) a real transfer.
  stop_auto = ->
    if sess.keep_timer
      pyro.timer.cancel sess.keep_timer
      sess.keep_timer = nil
    if sess.recon_timer
      pyro.timer.cancel sess.recon_timer
      sess.recon_timer = nil
    if sess.edit_timer -- sftp-12: stop polling open remote edits
      pyro.timer.cancel sess.edit_timer
      sess.edit_timer = nil
    sess.keep_pending = false

  -- sftp-12: "open remote file in the editor, upload back on save". The `e`
  -- key queues a download of the remote file into a scratch copy and opens it
  -- when the transfer lands; a small poller then watches every scratch copy.
  -- On save it silently re-lists the CURRENT dir (same silent-refresh channel
  -- as the keepalive, so the pane never navigates away) and consults the fresh
  -- listing: server unchanged -> upload directly; changed -> [y/N] prompt
  -- first. Edits whose directory is not currently displayed are skipped until
  -- the user browses back to them.
  find_server_entry = (name) ->
    for en in *sess.remote_all
      return en if not en.is_dir and en.name == name
    nil

  upload_edit = (rec, srv_entry) ->
    return unless rec
    -- Mark this saved version handled right away: a save during the
    -- transfer starts a fresh cycle instead of double-uploading.
    RemoteEdit.mark_synced rec, pyro.fs.size(rec.lpath), pyro.fs.mtime(rec.lpath)
    if srv_entry
      RemoteEdit.resync rec, srv_entry.size, srv_entry.mtime
      rec.server_dirty = true -- our own put will move the server mtime again
    rec.await_upload = true
    sess.status = "Uploading edit of #{rec.name}..."
    enqueue_transfer "upload", rec.name, rec.lpath, rec.remote, tonumber(pyro.fs.size(rec.lpath)) or rec.server_size

  process_edit_check = (rec) ->
    cur = find_server_entry rec.name
    if cur and not RemoteEdit.server_changed(rec, cur.size, cur.mtime)
      upload_edit rec, cur
    else
      sess.prompt_mode = "confirm_edit_upload"
      sess.edit_prompt = rec
      sess.confirm_text = RemoteEdit.prompt_text rec.name, cur and cur.size
      draw_tab!

  check_edit_saves = ->
    return if not sess.xfer_id or sess.user_closed
    return if sess.prompt_mode or sess.xfer_todo or sess.scan or sess.remote_collect
    return if sess.keep_pending or sess.edit_pending or sess.edit_check or sess.queue.active_id
    for lpath, rec in pairs(sess.edit_files)
      cur = pyro.fs.size lpath
      if not cur
        -- editor deleted/renamed the scratch copy: stop tracking it
        sess.edit_files[lpath] = nil
      elseif parent_remote(rec.remote) == sess.remote_cwd and RemoteEdit.local_changed rec, cur, pyro.fs.mtime(lpath)
        sess.edit_check = rec
        sess.keep_pending = true -- route the listing to the silent-refresh path
        unless pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd
          sess.keep_pending = false -- channel busy: retry on the next tick
          sess.edit_check = nil
        return

  start_keepalive = ->
    return if sess.keep_timer
    sess.keep_timer = pyro.timer.every 45000, ->
      if sess.xfer_id and not sess.queue.active_id and not sess.scan and not sess.keep_pending
        sess.keep_pending = true
        pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd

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
          -- sftp-10: land in the site's remembered folder when we have one;
          -- the plain server default stays as the fallback (see "error").
          default_cwd = ev.cwd or "/"
          sess.default_cwd = default_cwd
          remembered = Sites.start_dir entry
          target = if remembered != "" then remembered else default_cwd
          sess.pending_initial = target != default_cwd
          sess.remote_cwd = target
          Reconnect.reset sess.recon
          sess.was_connected = true
          sess.status = "Connected (#{sess.remote_cwd}). Loading directory..."
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd
          start_keepalive! -- sftp-09: keep the control channel warm from here on
          unless sess.edit_timer
            -- sftp-12: poll open remote edits for saves (upload-back).
            sess.edit_timer = pyro.timer.every 1500, ->
              check_edit_saves!
        elseif ev.type == "dir_listed"
          if sess.remote_collect and sess.remote_collect.feed(ev.path, ev.entries)
            -- A staged scan listing: keep the pane untouched, ask for the next dir.
            pump_remote_scan!
          else
            -- A keepalive reply refreshes entries silently: no cursor/model
            -- reset and no status change (sftp-09).
            silent = sess.keep_pending
            sess.keep_pending = false
            moved = (ev.path or sess.remote_cwd) ~= sess.remote_cwd
            sess.remote_cwd = ev.path or sess.remote_cwd
            -- sftp-10: every directory we actually list becomes the site's
            -- next initial folder (self-heals a remembered dir that vanished).
            if Sites.remember_dir entry, sess.remote_cwd
              save_hosts! if persist_site
            sess.pending_initial = false
            list = { { name: "..", is_dir: true, size: 0 } }
            for e in *(ev.entries or {})
              table.insert list, e
            sess.remote_all = psort.sort_entries list, sess.sort_col, sess.sort_desc
            apply_view "remote"
            if silent
              n = #sess.remote_entries
              sess.remote_sel = 1 if sess.remote_sel > n
              sess.remote_scroll = 1 if sess.remote_scroll > n
            else
              SelectionModel.dir_changed sess.remote_model
              sess.remote_sel = 1
              sess.remote_scroll = 1
              reset_apply_all moved
              st = pane_status "remote"
              sess.status = st or "Ready (#{#sess.remote_entries - 1} items in #{sess.remote_cwd})"
            -- sftp-12: adopt fresh server snapshots once our own edit upload
            -- landed (its mtime moved), and answer any pending "changed on
            -- server?" check from this listing.
            for _, r in pairs(sess.edit_files)
              if r.server_dirty and parent_remote(r.remote) == sess.remote_cwd
                en = find_server_entry r.name
                RemoteEdit.resync r, en.size, en.mtime if en
            ec = sess.edit_check
            if ec and parent_remote(ec.remote) == sess.remote_cwd
              sess.edit_check = nil
              process_edit_check ec
        elseif ev.type == "transfer_done"
          ait = sess.queue.active_id
          ait_item = ait and TransferQueue.find(sess.queue, ait) or nil
          if ait and (ev.op == "get" or ev.op == "put")
            TransferQueue.complete sess.queue, ait, tonumber(ev.bytes) or 0
            log_transfer "done", {
              kind: if ev.op == "get" then "download" else "upload"
              name: ait_item and ait_item.name or tostring(ev.path or "")
              size: ait_item and ait_item.size or tonumber(ev.bytes) or 0
            }
            pump_queue!
          sess.status = "Done: #{ev.op} #{ev.path} (#{ev.bytes} bytes)"
          -- sftp-12: an edit-fetch that just landed opens in the editor; a
          -- finished edit-upload marks its record for a server-snapshot resync
          -- (the put moved the server mtime under us).
          if ait_item
            ed = sess.edit_pending
            if ed and ait_item.kind == "download" and ait_item.dest == ed.lpath
              sess.edit_pending = nil
              sess.edit_files[ed.lpath] = ed
              RemoteEdit.mark_synced ed, pyro.fs.size(ed.lpath), pyro.fs.mtime(ed.lpath)
              pyro.open_file ed.lpath
              sess.status = RemoteEdit.opened_text ed.name
            elseif ait_item.kind == "upload"
              for _, r in pairs(sess.edit_files)
                if r.await_upload and ait_item.dest == r.remote
                  r.await_upload = false
                  r.server_dirty = true
                  sess.status = RemoteEdit.uploaded_text r.name
          load_local sess.local_cwd
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd if sess.xfer_id
        elseif ev.type == "op_ok"
          sess.status = "OK: #{ev.op} #{ev.detail}"
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd if sess.xfer_id
        elseif ev.type == "error"
          cancel_scan! if sess.remote_collect and ev.op == "list_dir"
          sess.keep_pending = false -- a dropped keepalive surfaces as this error
          sess.edit_check = nil -- sftp-12: the poller retries on the next tick
          if sess.edit_pending and ev.op == "get"
            sess.edit_pending = nil -- a failed fetch-to-open is not half-open
          if sess.pending_initial and ev.op == "list_dir"
            -- sftp-10: remembered folder is gone/unreadable: fall back to the
            -- server default exactly once, then report the error as usual.
            sess.pending_initial = false
            sess.remote_cwd = sess.default_cwd or "/"
            sess.status = "Remembered folder unavailable, opening #{sess.remote_cwd}..."
            pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd
          sess.status = "Error (#{ev.op}): #{ev.message}"
          ait = sess.queue.active_id
          if ait and (ev.op == "get" or ev.op == "put")
            fit = TransferQueue.find sess.queue, ait
            TransferQueue.fail sess.queue, ait, ev.message
            log_transfer "failed", {
              kind: if ev.op == "get" then "download" else "upload"
              name: fit and fit.name or tostring(ev.path or "")
              size: fit and fit.size or 0
              error: tostring(ev.message or "error")
            }
            pump_queue! -- keep the queue moving past a failed item (FileZilla-style)
        elseif ev.type == "closed"
          sess.xfer_id = nil
          cancel_scan!
          sess.keep_pending = false
          sess.edit_pending = nil -- sftp-12: nothing half-open survives a drop;
          sess.edit_check = nil   -- the poller simply starts over on connect
          if sess.keep_timer
            pyro.timer.cancel sess.keep_timer
            sess.keep_timer = nil -- the channel is gone; ticks would bounce
          ait = sess.queue.active_id
          if ait
            dit = TransferQueue.find sess.queue, ait
            TransferQueue.fail sess.queue, ait, "disconnected"
            log_transfer "failed", {
              kind: dit and dit.kind or "download"
              name: dit and dit.name or "transfer"
              size: dit and dit.size or 0
              error: "disconnected"
            }
          -- sftp-09: auto-reconnect on a dropped connection, exponential
          -- backoff per the Reconnect policy, unless the user closed the tab
          -- or the very first connect never succeeded (bad host/typo: manual).
          dec = Reconnect.record_failure sess.recon
          if not sess.user_closed and sess.was_connected and dec.action == "retry"
            sess.status = Reconnect.status_text dec
            delay = dec.delay_ms > 0 and dec.delay_ms or 16
            sess.recon_timer = pyro.timer.after delay, ->
              sess.recon_timer = nil
              connect_remote! if not sess.xfer_id and not sess.user_closed
          else
            if sess.was_connected and dec.action == "giveup"
              sess.status = Reconnect.giveup_text dec
            else
              sess.status = "Disconnected. Press r or F5 to reconnect."
        draw_tab!
    if not cid
      sess.status = "Connect failed: #{tostring err}"
    else
      sess.xfer_id = cid
      pump_queue!
    draw_tab!

  sess.term_id = pyro.tui.open
    -- m2-07: explicit TUI kind — Workarea TUI (fills this tab, on_resize).
    kind: "workarea"
    title: "#{proto}: #{label}"
    -- m2-05: F1 in this tab shows the audit table's Transfer Tab rows.
    context: "workarea.ftp_sftp.transfer"
    cols: 100
    rows: 30
    on_resize: (tid, c, r) ->
      sess.cols = c
      sess.rows = r
      draw_tab!
    on_close: (tid) ->
      sess.user_closed = true -- sftp-09: a deliberate close never reconnects
      stop_auto!
      if sess.xfer_id
        pyro.sftp.close sess.xfer_id
        sess.xfer_id = nil
    on_input: (tid, bytes) ->
      if sess.log_view
        ln = #sess.tlog.entries
        if bytes == "\x1b[A"
          sess.log_sel -= 1 if sess.log_sel > 1
        elseif bytes == "\x1b[B"
          sess.log_sel += 1 if sess.log_sel < ln
        elseif bytes == "c" or bytes == "C"
          sess.tlog = TransferLog.new!
          sess.log_sel = 1
          sess.log_scroll = 1
          sess.status = "Transfer log cleared."
        elseif bytes == "l" or bytes == "L" or bytes == "q" or bytes == "Q" or bytes == "\x1b"
          sess.log_view = false
          sess.status = TransferLog.summary sess.tlog
        draw_tab!
        return
      if sess.queue_view
        if bytes == "\x1b[A"
          sess.queue_sel -= 1 if sess.queue_sel > 1
        elseif bytes == "\x1b[B"
          sess.queue_sel += 1 if sess.queue_sel < #sess.queue.items
        elseif bytes == "x" or bytes == "X"
          it = sess.queue.items[sess.queue_sel]
          if it
            res = TransferQueue.cancel sess.queue, it.id
            if res
              log_transfer "cancelled", kind: it.kind, name: it.name, size: it.size
            if res == "abort"
              -- The bundled sftp worker has no abort; the item is dropped and
              -- its late transfer_done/error event is ignored (no active id).
              sess.status = "Cancelled ##{it.id} #{it.name} (in-flight transfer will be ignored)."
            elseif res
              sess.status = "Cancelled ##{it.id} #{it.name}."
            else
              sess.status = "##{it.id} already #{it.state}; nothing to cancel."
        elseif bytes == "c" or bytes == "C"
          victims = [it for it in *sess.queue.items when it.state == "queued" or it.state == "active"]
          aborted = TransferQueue.cancel_all sess.queue
          for it in *victims
            log_transfer "cancelled", kind: it.kind, name: it.name, size: it.size
          sess.status = if aborted then "Queue cleared; active item dropped." else "Queue cleared."
        elseif bytes == "t" or bytes == "T"
          n = TransferQueue.retry_failed sess.queue
          sess.status = "Re-queued #{n} failed item(s)."
          pump_queue!
        elseif bytes == "q" or bytes == "Q" or bytes == "\x1b"
          sess.queue_view = false
          sess.status = TransferQueue.summary_text sess.queue
        draw_tab!
        return
      if sess.scan
        -- A scan is in flight: only Esc is accepted so the pane/cwd it was
        -- started from cannot change underneath the plan.
        if bytes == "\x1b"
          cancel_scan!
          sess.status = "Scan cancelled."
        draw_tab!
        return
      if sess.prompt_mode == "overwrite"
        apply_conflict_key bytes
        draw_tab!
        return
      elseif sess.prompt_mode == "confirm_delete"
        -- Destructive: only an explicit y / Enter proceeds (counted prompt above).
        if bytes == "\r" or bytes == "y" or bytes == "Y"
          pane = sess.op_pane
          cwd = if pane == "local" then sess.local_cwd else sess.remote_cwd
          items = sess.op_items or {}
          sess.prompt_mode = nil
          sess.op_pane = nil
          sess.op_items = nil
          SelectionModel.clear(if pane == "local" then sess.local_model else sess.remote_model)
          failed = nil
          for it in *items
            cmd, err = fops.plan pane, cwd, "delete", it
            if cmd
              run_op cmd
            else
              failed = tostring err
          sess.status = "Delete failed: #{failed}" if failed
        elseif bytes == "\x1b" or bytes == "n" or bytes == "N"
          sess.prompt_mode = nil
          sess.op_pane = nil
          sess.op_items = nil
          sess.status = "Delete cancelled."
        draw_tab!
        return
      elseif sess.prompt_mode == "confirm_resume"
        -- sftp-08: y resumes the held item at the partial offset, r restarts it
        -- from 0, n/Esc cancels the whole batch (same rule as the bulk prompt).
        rp = sess.resume_pending
        sess.prompt_mode = nil
        sess.confirm_text = nil
        sess.resume_pending = nil
        if bytes == "\r" or bytes == "y" or bytes == "Y"
          if rp
            enqueue_transfer rp.mode, rp.out, rp.item.src, rp.dest, rp.item.size, rp.offset
          pump_transfers!
        elseif bytes == "r" or bytes == "R"
          if rp
            sess.status = "Restarting #{rp.item.name} from 0..."
            enqueue_transfer rp.mode, rp.out, rp.item.src, rp.dest, rp.item.size
          pump_transfers!
        elseif bytes == "\x1b" or bytes == "n" or bytes == "N"
          sess.xfer_todo = nil
          sess.status = "Transfer cancelled."
        draw_tab!
        return
      elseif sess.prompt_mode == "confirm_edit_upload"
        -- sftp-12: y/Enter uploads the editor save over the (changed) server
        -- copy; n/Esc keeps the server copy. Either way this saved version is
        -- considered handled — the poller only asks again on a further change.
        rec = sess.edit_prompt
        sess.prompt_mode = nil
        sess.confirm_text = nil
        sess.edit_prompt = nil
        if bytes == "\r" or bytes == "y" or bytes == "Y"
          upload_edit rec, rec and find_server_entry(rec.name)
        elseif bytes == "\x1b" or bytes == "n" or bytes == "N"
          if rec
            RemoteEdit.mark_synced rec, pyro.fs.size(rec.lpath), pyro.fs.mtime(rec.lpath)
            sess.status = "Kept the server copy of #{rec.name}; your local edit was not uploaded."
        draw_tab!
        return
      elseif sess.prompt_mode == "confirm_upload" or sess.prompt_mode == "confirm_download"
        mode = sess.prompt_mode
        if bytes == "\r" or bytes == "y" or bytes == "Y"
          xfer_pairs = sess.confirm_pairs
          sess.prompt_mode = nil
          sess.confirm_pairs = nil
          sess.confirm_text = nil
          if xfer_pairs and #xfer_pairs > 0 and sess.xfer_id
            xmode = if mode == "confirm_upload" then "upload" else "download"
            -- The selection is consumed by the confirmed plan.
            SelectionModel.clear(if xmode == "upload" then sess.local_model else sess.remote_model)
            sess.xfer_todo = { mode: xmode, items: xfer_pairs, i: 1 }
            pump_transfers!
        elseif bytes == "\x1b" or bytes == "n" or bytes == "N"
          sess.prompt_mode = nil
          sess.confirm_pairs = nil
          sess.confirm_text = nil
          sess.status = "Transfer cancelled."
        draw_tab!
        return
      elseif sess.prompt_mode == "filter"
        -- sftp-11: filter-as-you-type. Every keystroke narrows the pane view;
        -- selections are index based, so each view change clears them and
        -- rewinds the cursor (FileZilla-style live narrowing).
        pane = sess.filter_pane or sess.active_pane
        if bytes == "\x1b"
          sess.prompt_mode = nil
          sess.prompt_text = ""
          if pane == "local"
            sess.filter_local = ""
          else
            sess.filter_remote = ""
          apply_view pane
          if pane == "local"
            SelectionModel.dir_changed sess.local_model
            sess.local_sel = 1
            sess.local_scroll = 1
          else
            SelectionModel.dir_changed sess.remote_model
            sess.remote_sel = 1
            sess.remote_scroll = 1
          sess.status = "Filter cleared."
        elseif bytes == "\r"
          sess.prompt_mode = nil
          sess.status = pane_status(pane) or "No filter set."
        elseif bytes == "\x7f"
          if #sess.prompt_text > 0
            sess.prompt_text = sess.prompt_text\sub(1, #sess.prompt_text - 1)
            if pane == "local"
              sess.filter_local = sess.prompt_text
            else
              sess.filter_remote = sess.prompt_text
            apply_view pane
            if pane == "local"
              SelectionModel.dir_changed sess.local_model
              sess.local_sel = 1
              sess.local_scroll = 1
            else
              SelectionModel.dir_changed sess.remote_model
              sess.remote_sel = 1
              sess.remote_scroll = 1
        elseif #bytes >= 1 and bytes\byte(1) >= 32 and bytes\byte(1) ~= 127
          sess.prompt_text ..= bytes
          if pane == "local"
            sess.filter_local = sess.prompt_text
          else
            sess.filter_remote = sess.prompt_text
          apply_view pane
          if pane == "local"
            SelectionModel.dir_changed sess.local_model
            sess.local_sel = 1
            sess.local_scroll = 1
          else
            SelectionModel.dir_changed sess.remote_model
            sess.remote_sel = 1
            sess.remote_scroll = 1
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
            elseif mode == "mkdir_local"
              cmd, err = fops.plan "local", sess.local_cwd, "mkdir", nil, { name: val }
              if cmd then run_op cmd else sess.status = "Mkdir failed: #{tostring err}"
            elseif mode == "rename_local"
              cmd, err = fops.plan "local", sess.local_cwd, "rename", { name: sess.rename_from, is_dir: sess.rename_isdir }, { new_name: val }
              if cmd then run_op cmd else sess.status = "Rename failed: #{tostring err}"
            elseif mode == "chmod_local" or (mode == "chmod" and sess.xfer_id)
              pane = if mode == "chmod_local" then "local" else "remote"
              cwd = if pane == "local" then sess.local_cwd else sess.remote_cwd
              cmode = fops.parse_mode val
              if cmode
                for it in *(sess.op_items or {})
                  cmd, err = fops.plan pane, cwd, "chmod", it, { mode: cmode }
                  if cmd then run_op cmd else sess.status = "Chmod failed: #{tostring err}"
              else
                sess.status = "Invalid octal mode (e.g. 644)"
              sess.op_pane = nil
              sess.op_items = nil
            elseif sess.xfer_id
              if mode == "mkdir"
                cmd, err = fops.plan "remote", sess.remote_cwd, "mkdir", nil, { name: val }
                if cmd then run_op cmd else sess.status = "Mkdir failed: #{tostring err}"
              elseif mode == "rename"
                cmd, err = fops.plan "remote", sess.remote_cwd, "rename", { name: sess.rename_from, is_dir: sess.rename_isdir }, { new_name: val }
                if cmd then run_op cmd else sess.status = "Rename failed: #{tostring err}"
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
      elseif bytes == "q" or bytes == "Q" -- Transfer Queue view
        sess.queue_view = true
        sess.queue_sel = math.max 1, #sess.queue.items
        sess.queue_scroll = 1
      elseif bytes == "l" or bytes == "L" -- Transfer Log view (sftp-13)
        sess.log_view = true
        sess.log_sel = math.max 1, #sess.tlog.entries
        sess.log_scroll = 1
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
      elseif bytes == " " or bytes == "\x14" -- Space / Ctrl+T: toggle selection at cursor
        if sess.active_pane == "local"
          SelectionModel.toggle sess.local_model, sess.local_sel if #sess.local_entries > 0
        elseif #sess.remote_entries > 0
          SelectionModel.toggle sess.remote_model, sess.remote_sel
      elseif bytes == "\x1b[1;2A" -- Shift+Up: extend selection range upward
        if sess.active_pane == "local"
          sess.local_sel = math.max 1, sess.local_sel - 1
          SelectionModel.range sess.local_model, sess.local_sel, #sess.local_entries
        else
          sess.remote_sel = math.max 1, sess.remote_sel - 1
          SelectionModel.range sess.remote_model, sess.remote_sel, #sess.remote_entries
      elseif bytes == "\x1b[1;2B" -- Shift+Down: extend selection range downward
        if sess.active_pane == "local"
          sess.local_sel = math.min math.max(1, #sess.local_entries), sess.local_sel + 1
          SelectionModel.range sess.local_model, sess.local_sel, #sess.local_entries
        else
          sess.remote_sel = math.min math.max(1, #sess.remote_entries), sess.remote_sel + 1
          SelectionModel.range sess.remote_model, sess.remote_sel, #sess.remote_entries
      elseif bytes == "\x01" -- Ctrl+A: select all in the active pane
        if sess.active_pane == "local"
          SelectionModel.select_all sess.local_model, #sess.local_entries
        else
          SelectionModel.select_all sess.remote_model, #sess.remote_entries
      elseif bytes == "\x1b" -- Esc: clear the active pane's filter first, else its selection
        pane = sess.active_pane
        if (pane == "local" and sess.filter_local ~= "") or (pane == "remote" and sess.filter_remote ~= "")
          if pane == "local"
            sess.filter_local = ""
          else
            sess.filter_remote = ""
          apply_view pane
          if pane == "local"
            SelectionModel.dir_changed sess.local_model
          else
            SelectionModel.dir_changed sess.remote_model
          sess.status = "Filter cleared."
        elseif pane == "local"
          SelectionModel.clear sess.local_model
        else
          SelectionModel.clear sess.remote_model
      elseif bytes == "/" -- sftp-11: filter-as-you-type in the active pane
        sess.filter_pane = sess.active_pane
        sess.prompt_mode = "filter"
        sess.prompt_text = if sess.active_pane == "local" then sess.filter_local else sess.filter_remote
      elseif bytes == "\x08" -- sftp-11: Ctrl+H toggles hidden files in both panes
        sess.show_hidden = not sess.show_hidden
        apply_view "local"
        apply_view "remote"
        SelectionModel.dir_changed sess.local_model
        SelectionModel.dir_changed sess.remote_model
        st = pane_status sess.active_pane
        if sess.show_hidden
          sess.status = st or "Hidden files shown."
        else
          sess.status = st or "Hidden files hidden."
      elseif bytes == "\r" -- Enter
        if sess.active_pane == "local"
          e = sess.local_entries[sess.local_sel]
          if e and e.is_dir
            next_p = if e.name == ".." then (pyro.fs.parent(sess.local_cwd) or sess.local_cwd) else pyro.fs.join(sess.local_cwd, e.name)
            load_local next_p
          elseif e and not e.is_dir and sess.xfer_id
            start_plan "upload", { e }
        else
          e = sess.remote_entries[sess.remote_sel]
          if e and e.is_dir and sess.xfer_id
            next_p = if e.name == ".." then parent_remote(sess.remote_cwd) else join_remote(sess.remote_cwd, e.name)
            sess.status = "Listing #{next_p}..."
            pyro.sftp.list_dir sess.xfer_id, next_p
          elseif e and not e.is_dir and sess.xfer_id
            start_plan "download", { e }
      elseif bytes == "\x7f" -- Backspace
        if sess.active_pane == "local"
          par = pyro.fs.parent sess.local_cwd
          load_local(par) if par
        elseif sess.xfer_id
          pyro.sftp.list_dir sess.xfer_id, parent_remote(sess.remote_cwd)
      elseif bytes == "u" or bytes == "U"
        if sess.xfer_id
          -- sftp-01 selection feeds sftp-02 bulk transfer; no selection = cursor row.
          picked = targets_of sess.local_entries, sess.local_model, sess.local_sel
          start_plan "upload", picked
      elseif bytes == "d" or bytes == "D"
        if sess.xfer_id
          picked = targets_of sess.remote_entries, sess.remote_model, sess.remote_sel
          start_plan "download", picked
      elseif bytes == "r" or bytes == "R" or bytes == "\x1b[15~" or bytes == "\x12"
        load_local sess.local_cwd
        if sess.xfer_id
          sess.status = "Refreshing #{sess.remote_cwd}..."
          pyro.sftp.list_dir sess.xfer_id, sess.remote_cwd
        else
          -- sftp-09: a manual connect restarts the auto-reconnect policy
          -- window from scratch (fresh 3 attempts if it drops again).
          Reconnect.reset sess.recon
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
      elseif bytes == "e" or bytes == "E"
        -- sftp-12: open a remote file in the editor; saving it uploads it back
        -- (behind the "changed on server?" check driven by the edit poller).
        if sess.active_pane == "remote" and sess.xfer_id
          e = sess.remote_entries[sess.remote_sel]
          if sess.edit_pending
            sess.status = "Still fetching a file to edit..."
          elseif e and not e.is_dir and e.name != ".."
            rpath = join_remote sess.remote_cwd, e.name
            lpath = RemoteEdit.local_path pyro.fs.config_dir!, entry.host, rpath
            unless lpath
              sess.status = "Cannot edit a file named '#{e.name}'."
            else
              parent_dir = lpath\match "^(.*)[/\\][^/\\]*$"
              pyro.fs.mkdir parent_dir if parent_dir
              -- a stale scratch copy must never mix into this download
              pyro.fs.remove lpath if pyro.fs.size lpath
              rec = RemoteEdit.new_record e.name, rpath, lpath, e.size, e.mtime
              sess.edit_pending = rec
              sess.status = "Fetching #{e.name} to open in the editor..."
              enqueue_transfer "download", e.name, rpath, lpath, e.size or 0
          else
            sess.status = "Press e on a remote file to edit it."
        else
          sess.status = "Press e on a remote file to edit it."
      elseif bytes == "m" or bytes == "M"
        if sess.active_pane == "local"
          sess.prompt_mode = "mkdir_local"
          sess.prompt_text = ""
        elseif sess.xfer_id
          sess.prompt_mode = "mkdir"
          sess.prompt_text = ""
      elseif bytes == "f" or bytes == "F" or bytes == "\x1b[OQ" -- rename (f or F2), cursor row
        pane = sess.active_pane
        e = if pane == "local" then sess.local_entries[sess.local_sel] else sess.remote_entries[sess.remote_sel]
        if e and e.name ~= ".." and (pane == "local" or sess.xfer_id)
          sess.prompt_mode = if pane == "local" then "rename_local" else "rename"
          sess.rename_from = e.name
          sess.rename_isdir = e.is_dir
          sess.prompt_text = e.name
      elseif bytes == "c" or bytes == "C" -- chmod (octal prompt); selection or cursor row
        pane = sess.active_pane
        if pane == "local" or sess.xfer_id
          picked = if pane == "local"
            targets_of sess.local_entries, sess.local_model, sess.local_sel
          else
            targets_of sess.remote_entries, sess.remote_model, sess.remote_sel
          if #picked > 0
            sess.prompt_mode = if pane == "local" then "chmod_local" else "chmod"
            sess.op_pane = pane
            sess.op_items = [{ name: e.name, is_dir: e.is_dir, size: e.size or 0 } for e in *picked]
            sess.prompt_text = ""
      elseif bytes == "=" or bytes == "+" -- sftp-14: pane comparison highlight
        sess.compare_on = not sess.compare_on
        sess.cmp_stats = nil
        if sess.compare_on
          cs = cmp_stats!
          sess.status = "Compare on (#{Compare.summary cs.stats, cs.rstats})  #{Compare.legend!}"
        else
          sess.status = "Compare off."
      elseif bytes == "\x05" -- ssh-10: Ctrl+E opens an SSH terminal at the remote pane's folder
        if sess.xfer_id and sess.remote_cwd != ""
          payload, err = Handoff.ssh_payload entry, sess.remote_cwd
          if payload
            note = Handoff.publish "pyro.open_ssh_here", payload
            if note == "sent"
              sess.status = "Opening an SSH terminal at #{sess.remote_cwd}..."
            else
              sess.status = "Queued: the SSH tab will open at #{sess.remote_cwd} when it next starts."
          else
            sess.status = "SSH here: #{err}"
        else
          sess.status = "SSH here: connect the remote pane first (r)."
      elseif bytes == "n" or bytes == "N" or bytes == "s" or bytes == "S" or bytes == "t" or bytes == "T" or bytes == "p" or bytes == "P"
        colmap = { n: "name", s: "size", t: "modified", p: "perms" }
        sess.sort_col, sess.sort_desc = psort.toggle sess.sort_col, sess.sort_desc, colmap[bytes\lower!]
        sess.local_all = psort.sort_entries sess.local_all, sess.sort_col, sess.sort_desc
        sess.remote_all = psort.sort_entries sess.remote_all, sess.sort_col, sess.sort_desc
        apply_view "local"
        apply_view "remote"
        -- Selections are index based: re-sorting invalidates them.
        SelectionModel.dir_changed sess.local_model
        SelectionModel.dir_changed sess.remote_model
        dir_txt = if sess.sort_desc then "desc" else "asc"
        sess.status = "Sort: #{sess.sort_col} #{dir_txt} (dirs first)"
      elseif bytes == "\x1b[3~" -- Delete selection / cursor row (counted confirm first)
        pane = sess.active_pane
        if pane == "local" or sess.xfer_id
          picked = if pane == "local"
            targets_of sess.local_entries, sess.local_model, sess.local_sel
          else
            targets_of sess.remote_entries, sess.remote_model, sess.remote_sel
          if #picked > 0
            sess.prompt_mode = "confirm_delete"
            sess.op_pane = pane
            sess.op_items = [{ name: e.name, is_dir: e.is_dir, size: e.size or 0 } for e in *picked]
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
  title = if ui.mode == "form" then " FTP / SFTP Site Form " elseif ui.mode == "quick" then " FTP / SFTP Quick Connect " else " FTP / SFTP Site Manager (Ctrl+Alt+F) "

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
      last_disp = if h.last_dir and h.last_dir != "" then h.last_dir else "(server default)"
      pyro.tui.print info_x + 1, 10, "Last : #{pad_right(last_disp, info_w - 9)}", C.LGRAY, C.BLUE -- sftp-10
    else
      pyro.tui.print info_x + 1, 4, "No sites match.", C.DGRAY, C.BLUE

    pyro.tui.print info_x + 1, 12, "Shortcuts:", C.YELLOW, C.BLUE
    pyro.tui.print info_x + 1, 13, "[Enter]  Open Transfer Tab", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 14, "[Ctrl+N] New Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 15, "[Ctrl+E] Edit Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 16, "[Ctrl+K] Clone Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 17, "[Ctrl+D] Delete Site", C.LGRAY, C.BLUE
    pyro.tui.print info_x + 1, 18, "[Ctrl+O] Quick Connect", C.LGRAY, C.BLUE -- sftp-10
    pyro.tui.print info_x + 1, 19, "[Esc]    Close", C.LGRAY, C.BLUE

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

  elseif ui.mode == "quick"
    -- sftp-10: one-line quick connect, FileZilla-style.
    pyro.tui.print 4, 3, "Quick Connect:", C.WHITE, C.BLUE
    pyro.tui.print 4, 5, "Format: [proto://][user@]host[:port][/remote/dir]", C.DGRAY, C.BLUE
    pyro.tui.print 4, 6, "Examples: bob@files.example.org:2222  ftp://mirror.example.net", C.DGRAY, C.BLUE
    pyro.tui.print 4, 8, "Address : #{pad_right(ui.quick .. "_", cols - 16)}", C.YELLOW, C.BLUE
    pyro.tui.print 4, 10, "[Enter] Connect   [Esc] Cancel   (sftp default; ftp:// for FTP)", C.LCYAN, C.BLUE

  pyro.tui.hline 1, rows - 3, cols - 2, C.LCYAN, false
  msg = if ui.status_msg ~= "" then ui.status_msg else "Config: #{hosts_file_path!}"
  pyro.tui.print 2, rows - 2, pad_right(msg, cols - 4), C.YELLOW, C.BLUE

close_ui = ->
  ui.open = false
  pyro.tui.close!

on_key = (ev) ->
  return unless ui.open
  key = ev.key

  if ui.mode == "quick" -- sftp-10: quick-connect input
    if key == "Escape"
      ui.mode = "list"
    elseif key == "Enter"
      entry, err = Sites.parse_quick ui.quick
      if entry
        -- Reuse the saved site when it exists: that is what carries the
        -- remembered folder (and gets it persisted again). A path in the
        -- address itself wins over the stored folder for this session.
        idx = Sites.find_site ui.hosts, entry
        site = if idx then ui.hosts[idx] else entry
        site.last_dir = entry.last_dir if entry.last_dir != ""
        close_ui!
        open_transfer_tab site
        return
      ui.status_msg = "Quick connect: #{err}"
    elseif key == "Backspace"
      ui.quick = ui.quick\sub(1, #ui.quick - 1)
    elseif ev.text and #ev.text > 0 and not ev.ctrl and not ev.alt
      ui.quick ..= ev.text
    render_ui!
    return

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
          last_dir: if ui.edit_idx and ui.hosts[ui.edit_idx] then ui.hosts[ui.edit_idx].last_dir or "" else "" -- sftp-10: survive edits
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
      copy, err = Sites.duplicate ui.hosts, cur.idx
      if copy
        save_hosts!
        apply_filter!
        for i, item in ipairs ui.filtered -- select the clone
          if item.host == copy
            ui.selected = i
            break
        ui.status_msg = "Duplicated as '#{copy.name}'"
      else
        ui.status_msg = "Duplicate failed: #{err}"
  elseif ctrl_ch == "d"
    cur = ui.filtered[ui.selected]
    if cur
      removed = Sites.remove ui.hosts, cur.idx
      save_hosts!
      apply_filter!
      ui.status_msg = "Removed '#{removed.name}'" if removed
  elseif ctrl_ch == "o" -- sftp-10: quick connect
    ui.mode = "quick"
    ui.quick = ""
    ui.status_msg = ""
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
    -- m2-07: explicit TUI kind — fixed grid Popup TUI.
    kind: "popup"
    -- m2-05: the keys the F1 dialog shows while this popup owns the keyboard.
    context: "popup.ftp_sftp.sites"
    cols: ui.cols
    rows: ui.rows
    window: false
    on_key: on_key
    on_close: ->
      ui.open = false
  render_ui!

pyro.command "open", open_ui, "FTP / SFTP: Site Manager & Dual-Pane Client"

-- ssh-10: cross-open from an SSH tab (F4 there): open a Dual-Pane tab on that
-- host and land in the folder the terminal reported (best-effort pwd probe on
-- the SSH side). A handoff queued while this plugin slept is drained now.
open_from_handoff = (payload) ->
  site, err = Handoff.sftp_site payload
  if site
    open_transfer_tab site
  else
    pyro.alert "Open in SFTP", tostring(err)

pyro.on "pyro.open_sftp_here", open_from_handoff

pending_handoff = pyro._handoff and Handoff.take(pyro._handoff, "pyro.open_sftp_here")
open_from_handoff pending_handoff if pending_handoff

on_deactivate = ->
  if ui.open
    ui.open = false
    pyro.tui.close!

{ :on_deactivate, :pad_right, :SelectionModel, :BulkTransfer, :OverwritePolicy, :TransferQueue, :TransferLog, :RecursePlan, :fops, :psort, :PaneFilter, :Resume, :RemoteEdit, :Reconnect, :Sites, :Compare, :Handoff }
