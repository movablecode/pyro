-- 06_sftp_tui.moon: Real localhost SFTP dual-pane FileZilla-style TUI with natural demo paths (1200x750)
shot.set_cwd "/tmp/pyro-demo"
shot.init {
  width: 1200
  height: 750
  scale: 1.5
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/README.md"
}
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
    name: "demo-sftp (prod-01)"
    protocol: "sftp"
    host: "localhost"
    port: 22
    user: "]] .. user .. [["
  }
}
]]
wf\close!

shot.command "ftp_sftp:open"
shot.wait_ms 100
shot.tui_key "Enter", false, false, false

shot.wait_until (->
  txt = shot.term_text!
  txt\find("LOCAL:", 1, true) ~= nil and txt\find("REMOTE:", 1, true) ~= nil and txt\find("Ready (", 1, true) ~= nil
), 6000

shot.term_input "\t"
shot.wait_ms 30
shot.term_input "g"
shot.wait_ms 30
for _ = 1, 24
  shot.term_input "\x7f"
target_remote = "/tmp/pyro-demo-remote"
for i = 1, #target_remote
  shot.term_input target_remote\sub(i, i)
shot.term_input "\r"

shot.wait_until (->
  txt = shot.term_text!
  txt\find("/tmp/pyro-demo-remote", 1, true) ~= nil and txt\find("deploy.sh", 1, true) ~= nil
), 6000

shot.mask_term user, "demo"
shot.mask_term "/tmp/pyro-demo-remote", "/srv/app             "
shot.mask_term "/tmp/pyro-demo", "~/projects/pyro"
shot.capture_png "assets/screenshots/sftp-tui.png"

-- Restore original ftp_hosts.moon
if orig_hosts
  rf = assert io.open(hosts_file, "w")
  rf\write orig_hosts
  rf\close!
else
  os.remove hosts_file
