-- 03_themes.moon: Full-screen cycling GIF across dark & light color schemes
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/plugins/ssh_terminal.moon"
}
shot.set_cursor 140, 12
shot.gif_begin 800, 500

shot.set_theme "Pyro Dark", "base16-ocean.dark"
shot.gif_frame 1200

shot.set_theme "Pyro Dark", "Solarized (dark)"
shot.gif_frame 1200

shot.set_theme "Pyro Dark", "InspiredGitHub"
shot.gif_frame 1400

shot.gif_end "assets/screenshots/themes.gif"
