-- 02_multi_cursor.moon: 5 visible occurrences of `self` on lines 124..128 -> Ctrl+D x5 -> simultaneous edit to `this`
shot.init {
  width: 1200
  height: 750
  scale: 1.5
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/editor/buffer.rs"
}
shot.set_cursor 123, 27
shot.scroll_to 2864.0
shot.gif_begin 1200, 750
-- First frame already shows 3 visible selections on lines 124, 125, 126
for _ = 1, 3
  shot.command "select_word"
shot.gif_frame 800
-- Add 4th & 5th visible selections on lines 127, 128
shot.command "select_word"
shot.gif_frame 450
shot.command "select_word"
shot.gif_frame 550
-- Simultaneously replace all 5 visible `self` with `this` and hold 1s
shot.type_text "this"
shot.gif_frame 1000
shot.gif_end "assets/screenshots/multi-cursor.gif"
