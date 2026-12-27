---
layout: home

hero:
  name: pyro
  text: the EDITOR for kode entertainer
  tagline: A lightweight, fast, hackable text editor written in Rust with first-class LuaJIT & MoonScript scripting.
  image:
    src: /logo.png
    alt: pyro logo
  actions:
    - theme: brand
      text: User Manual
      link: /manual/getting-started/installation
    - theme: alt
      text: Plugin Reference
      link: /plugins/overview
    - theme: alt
      text: Download Latest
      link: https://github.com/movablecode/pyro/releases/latest

features:
  - icon: ⚡
    title: Ultra-Lightweight Hybrid Rendering
    details: Built on winit + softbuffer + cosmic-text CPU 2D blitting and ropey ropes—instant startup, crisp text, zero Electron/GPU bloat.
  - icon: 🚀
    title: Fast on Large Files
    details: O(log N) binary-search viewport culling, edit_version layout caching, incremental syntect highlighting, and zero-span plain-text fast path.
  - icon: 🎯
    title: Sublime-Inspired Ergonomics
    details: Multi-cursor (Ctrl+D, Alt+F3, Ctrl+Shift+L), Goto Anything (Ctrl+P), Command Palette (Ctrl+Shift+P), Find in Files (Ctrl+Shift+F), 2-key chords, and bookmarks.
  - icon: 🎨
    title: Themes & Color Schemes
    details: Supports .tmTheme syntax color schemes and .pyro-theme.moon UI themes across built-in, installed, and local tiers.
  - icon: 🌙
    title: LuaJIT (FFI) + MoonScript & Lazy Plugins
    details: Configure settings, keybindings, themes, and lazy-loaded plugins (pyro-plugin.moon) in MoonScript or Lua with package management and __FFI.
  - icon: 📺
    title: Virtual TUI Subsystem
    details: Build DOS / Turbo Pascal-inspired terminal overlays or independent OS tool windows via pyro.tui.* — now with truecolor cells, glyph-cache text and an anti-aliased tiny-skia pixel layer for quote boards and charts (new in 0.6).
  - icon: 🌐
    title: Built-in Terminal, SSH & FileZilla-Style FTP/SFTP
    details: Integrated PTY terminal tabs, PuTTY-style SSH manager, dual-pane FTP/SFTP client, and MDIR file selector ready out of the box.
  - icon: 🔌
    title: PNT Network Thread & Pub/Sub Bus
    details: Dedicated on-demand async network thread (tokio + isolated LuaJIT VM) for non-blocking TCP/TLS networking and wildcard pub/sub events.
  - icon: 🔄
    title: In-App Auto-Updater
    details: Startup and manual GitHub Release checks with in-app download progress and self-relaunch.
  - icon: 🔊
    title: Lazy Audio Engine (pyro.sound)
    details: Zero-startup-cost PCM WAV playback via cpal with music, ambient, sfx, and voice channels, fade in/out, and fail-open fallback.
    link: /plugins/api/sound
    linkText: Audio API Reference
---

<div class="pyro-showcase">
  <img class="pyro-screenshot" src="/screenshot.png" alt="pyro editor screenshot" />

  <h2>Screenshots</h2>
  <div style="display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr)); gap: 16px; margin: 16px 0 32px;">
    <figure style="margin: 0;"><img src="/screenshots/edit-complex-code.png" alt="Code Editing & Sidebar" /><figcaption>Code Editing &amp; Sidebar</figcaption></figure>
    <figure style="margin: 0;"><img src="/screenshots/multi-cursor.gif" alt="Multi-Cursor Editing" /><figcaption>Multi-Cursor Editing</figcaption></figure>
    <figure style="margin: 0;"><img src="/screenshots/ssh-terminal.png" alt="SSH Terminal Tabs" /><figcaption>SSH Terminal Tabs</figcaption></figure>
    <figure style="margin: 0;"><img src="/screenshots/sftp-tui.png" alt="FileZilla-Style FTP/SFTP TUI" /><figcaption>FileZilla-Style FTP/SFTP TUI</figcaption></figure>
    <figure style="margin: 0;"><img src="/screenshots/themes.gif" alt="UI Themes & Color Schemes" /><figcaption>UI Themes &amp; Color Schemes</figcaption></figure>
    <figure style="margin: 0;"><img src="/screenshots/plugins-palette.png" alt="Command Palette & Plugins" /><figcaption>Command Palette &amp; Plugins</figcaption></figure>
    <figure style="margin: 0;"><img src="/screenshots/auto-update.gif" alt="In-App Auto-Updater" /><figcaption>In-App Auto-Updater</figcaption></figure>
  </div>

  <div class="pyro-built">
    <h2>How pyro is built</h2>
    <p>
      <code>pyro</code> is designed, directed, and reviewed by humans, while 100% of its source code is written by AI coding agents. Every change is verified with <code>542</code> passing unit &amp; integration tests (<code>551</code> total including <code>9</code> ignored tests), 4-target OS CI builds (Windows, Linux, macOS arm64/x86_64), resource-leak regression tests (including 1,000-cycle plugin load/unload and TCP registry-key checks), and <code>0</code> compiler warnings.
    </p>
  </div>

  <div class="pyro-sponsor">
    <a href="https://www.billycrew.com/" target="_blank" rel="noopener noreferrer">
      <img src="/billycrew-logo.png" alt="BillyCrew Inc." />
    </a>
    <div>Supported by <a href="https://www.billycrew.com/" target="_blank" rel="noopener noreferrer"><strong>BillyCrew Inc.</strong></a></div>
  </div>
</div>
