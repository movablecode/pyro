-- 01_edit_complex_code.moon: Dense syntax-highlighted Rust file at 1200x750 with clean line-snapped scroll
shot.init {
  width: 1200
  height: 750
  scale: 1.5
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/editor/buffer.rs"
}
shot.open_file "/tmp/pyro-demo/src/lua_vm.rs"
shot.open_file "/tmp/pyro-demo/src/main.rs"
shot.set_cursor 140, 18
shot.snap_scroll!
shot.capture_png "assets/screenshots/edit-complex-code.png"
