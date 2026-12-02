-- 06_sftp_tui.moon: Real localhost SFTP dual-pane FileZilla-style TUI
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "."
  file: "README.md"
}
shot.command "toggle_sidebar"
user = shot.env_user!
cfg_dir = shot.config_dir!
hosts_file = cfg_dir .. "/ftp_hosts.moon"
orig_hosts = nil
f = io.open hosts_file, "r"
if f
  orig_hosts = f\read "*a"
  f\close!

wf = assert io.open(hosts_file, "w")
wf\write [[
return {
  {
    name: "demo-sftp (localhost)"
    protocol: "sftp"
    host: "localhost"
    port: 22
    user: "]] .. user .. [["
    remote_path: "/tmp"
  }
}
]]
wf\close!

shot.command "ftp_sftp:open"
shot.wait_ms 100
shot.tui_key "Enter", false, false, false

shot.wait_until (->
  txt = shot.term_text!
  txt\find("LOCAL:", 1, true) ~= nil and txt\find("REMOTE:", 1, true) ~= nil and txt\find("Cargo.toml", 1, true) ~= nil
), 6000

shot.mask_term user, "demo"
shot.capture_png "assets/screenshots/sftp-tui.png"

-- Restore original ftp_hosts.moon
if orig_hosts
  rf = assert io.open(hosts_file, "w")
  rf\write orig_hosts
  rf\close!
else
  os.remove hosts_file
