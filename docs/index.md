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
    details: Multi-cursor (Ctrl+D, Alt+F3, Ctrl+Shift+L), Goto Anything (Ctrl+P), Command Palette (Ctrl+Shift+P), 2-key chords, and bookmarks.
  - icon: 🌙
    title: LuaJIT (FFI) + MoonScript
    details: Configure settings, keybindings, themes, and full-featured plugins in MoonScript or Lua with pyro.* APIs and built-in __FFI.
  - icon: 📺
    title: Virtual TUI Subsystem
    details: Build DOS / Turbo Pascal-inspired terminal overlays or independent OS tool windows directly from plugins via pyro.tui.*.
  - icon: 🌐
    title: Built-in Terminal, SSH & SFTP
    details: Integrated PTY terminal, SSH client, and SFTP file browser plugins ready out of the box and extensible via pyro.term, pyro.ssh, and pyro.sftp.
---

<div class="pyro-showcase">
  <img class="pyro-screenshot" src="/screenshot.png" alt="pyro editor screenshot" />

  <div class="pyro-sponsor">
    <a href="https://www.billycrew.com/" target="_blank" rel="noopener noreferrer">
      <img src="/billycrew-logo.png" alt="BillyCrew Inc." />
    </a>
    <div>Supported by <a href="https://www.billycrew.com/" target="_blank" rel="noopener noreferrer"><strong>BillyCrew Inc.</strong></a></div>
  </div>
</div>
