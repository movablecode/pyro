-- 02_multi_cursor.moon: Ctrl+D repeated occurrence selection -> simultaneous edit -> atomic Undo
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/editor/buffer.rs"
}
shot.set_cursor 570, 12
shot.gif_begin 800, 500
shot.gif_frame 500
for _ = 1, 4
  shot.command "select_word"
  shot.gif_frame 380
shot.type_text "buf_"
shot.gif_frame 650
shot.type_text "entry"
shot.gif_frame 900
shot.command "undo"
shot.gif_frame 700
shot.gif_end "assets/screenshots/multi-cursor.gif"
