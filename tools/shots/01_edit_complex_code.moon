-- 01_edit_complex_code.moon: Dense syntax-highlighted Rust file in clean /tmp/pyro-demo workspace
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/editor/buffer.rs"
}
shot.open_file "/tmp/pyro-demo/src/lua_vm.rs"
shot.open_file "/tmp/pyro-demo/src/main.rs"
shot.set_cursor 180, 32
-- Snap scroll_y to exact 24px line boundary so bottom line is not half-clipped
shot.scroll_to 3960.0
shot.capture_png "assets/screenshots/edit-complex-code.png"
