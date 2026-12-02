-- 04_plugins_palette.moon: Command Palette filtered to Package commands
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/main.rs"
}
shot.set_cursor 120, 10
shot.palette "Package:"
shot.capture_png "assets/screenshots/plugins-palette.png"
