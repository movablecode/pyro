-- 03_themes.moon: Full-screen 1200x750 cycling GIF across dark & light color schemes
shot.init {
  width: 1200
  height: 750
  scale: 1.5
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/plugins/ssh_terminal.moon"
}
shot.set_cursor 140, 12
shot.snap_scroll!
shot.gif_begin 1200, 750

shot.set_theme "Pyro Dark", "base16-ocean.dark"
shot.gif_frame 1200

shot.set_theme "Pyro Dark", "Solarized (dark)"
shot.gif_frame 1200

shot.set_theme "Pyro Dark", "InspiredGitHub"
shot.gif_frame 1400

shot.gif_end "assets/screenshots/themes.gif"
