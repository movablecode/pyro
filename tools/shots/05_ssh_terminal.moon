-- 05_ssh_terminal.moon: Real localhost sshd key-auth session on /tmp/pyro-demo
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/README.md"
}
user = shot.env_user!
shot.lua_eval [[
  local tid = pyro.term.create({ title = "ssh: demo@prod-01", cols = 100, rows = 30 })
  _G.__shot_term_id = tid
  local sid, err = pyro.ssh.connect({
    host = "localhost",
    port = 22,
    cols = 100,
    rows = 30,
    on_data = function(id, bytes)
      pyro.term.write(_G.__shot_term_id, bytes)
    end,
  })
  assert(sid, err or "ssh connect failed")
  _G.__shot_ssh_id = sid
]]

shot.wait_ms 800
shot.lua_eval [[
  pyro.ssh.send(_G.__shot_ssh_id, "unset PROMPT_COMMAND; export LC_ALL=C PS1='demo@prod-01:~/pyro$ '; cd /tmp/pyro-demo && printf '\\033]0;ssh: demo@prod-01\\007'; clear; ls -la --color=always\r")
]]

shot.wait_until (->
  txt = shot.term_text!
  txt\find("Cargo.toml", 1, true) ~= nil and txt\find("demo@prod-01", 1, true) ~= nil
), 5000

shot.mask_term user, "demo"
shot.capture_png "assets/screenshots/ssh-terminal.png"
shot.lua_eval "if _G.__shot_ssh_id then pyro.ssh.close(_G.__shot_ssh_id) end"
