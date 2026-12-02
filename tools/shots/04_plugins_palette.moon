-- 04_plugins_palette.moon: Command Palette filtered to Package commands (1200x750)
shot.init {
  width: 1200
  height: 750
  scale: 1.5
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/main.rs"
}
shot.set_cursor 120, 10
shot.snap_scroll!
shot.palette "Package:"
shot.capture_png "assets/screenshots/plugins-palette.png"
