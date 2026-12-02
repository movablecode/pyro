-- 01_edit_complex_code.moon: Dense syntax-highlighted Rust file + sidebar + multi-tabs + bracket highlight
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "."
  file: "src/editor/buffer.rs"
}
shot.open_file "src/lua_vm.rs"
shot.open_file "src/main.rs"
shot.set_cursor 180, 32
shot.capture_png "assets/screenshots/edit-complex-code.png"
