-- 02_multi_cursor.moon: Starts with 3 cursors already active, adds 4th, edits simultaneously, atomic Undo, 1s hold
shot.init {
  width: 1200
  height: 750
  scale: 1.5
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/editor/buffer.rs"
}
shot.set_cursor 570, 12
shot.snap_scroll!
shot.gif_begin 1200, 750
for _ = 1, 3
  shot.command "select_word"
shot.gif_frame 700
shot.command "select_word"
shot.gif_frame 450
shot.type_text "buf_entry"
shot.gif_frame 850
shot.command "undo"
shot.gif_frame 1000
shot.gif_end "assets/screenshots/multi-cursor.gif"
