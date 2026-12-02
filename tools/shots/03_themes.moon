-- 03_themes.moon: Side-by-side comparison of 3 themes / color schemes (editor canvas focused)
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "."
  file: "plugins/ssh_terminal.moon"
}
shot.command "toggle_sidebar"
shot.set_cursor 140, 12

shot.set_theme "Pyro Dark", "base16-ocean.dark"
shot.capture_png "/tmp/pyro_shot_theme_1.png"

shot.set_theme "Pyro Dark", "Solarized (dark)"
shot.capture_png "/tmp/pyro_shot_theme_2.png"

shot.set_theme "Pyro Dark", "InspiredGitHub"
shot.capture_png "/tmp/pyro_shot_theme_3.png"

shot.collage_png {
  "/tmp/pyro_shot_theme_1.png"
  "/tmp/pyro_shot_theme_2.png"
  "/tmp/pyro_shot_theme_3.png"
}, "assets/screenshots/themes.png"

os.remove "/tmp/pyro_shot_theme_1.png"
os.remove "/tmp/pyro_shot_theme_2.png"
os.remove "/tmp/pyro_shot_theme_3.png"
