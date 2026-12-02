-- 07_auto_update.moon: Mock in-app auto-updater flow (no network requests)
shot.init {
  width: 1600
  height: 1000
  scale: 2.0
  project: "/tmp/pyro-demo"
  file: "/tmp/pyro-demo/src/main.rs"
}
shot.set_cursor 80, 10
shot.gif_begin 800, 500
shot.gif_frame 500
shot.show_update_modal { kind: "prompt", tag: "v0.6.0" }
shot.gif_frame 1000
shot.show_update_modal { kind: "progress", tag: "v0.6.0", progress: 0.25, status: "Downloading pyro-v0.6.0...", downloaded_mb: 2.10, total_mb: 8.40 }
shot.gif_frame 650
shot.show_update_modal { kind: "progress", tag: "v0.6.0", progress: 0.65, status: "Downloading pyro-v0.6.0...", downloaded_mb: 5.46, total_mb: 8.40 }
shot.gif_frame 650
shot.show_update_modal { kind: "progress", tag: "v0.6.0", progress: 1.0, status: "Verifying checksum...", downloaded_mb: 8.40, total_mb: 8.40 }
shot.gif_frame 550
shot.show_update_modal { kind: "ready", tag: "v0.6.0" }
shot.gif_frame 900
shot.gif_end "assets/screenshots/auto-update.gif"
