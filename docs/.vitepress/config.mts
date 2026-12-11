import { defineConfig } from 'vitepress'

export default defineConfig({
  title: 'pyro',
  description: 'the EDITOR for kode entertainer — Lightweight, fast, hackable text editor in Rust with LuaJIT & MoonScript.',
  base: '/pyro/',
  cleanUrls: true,

  markdown: {
    languageAlias: {
      moonscript: 'lua',
      moon: 'lua',
    },
  },

  head: [
    ['link', { rel: 'icon', href: '/pyro/pyro.ico' }],
    ['meta', { name: 'theme-color', content: '#f59e0b' }],
  ],

  themeConfig: {
    logo: '/logo.png',
    siteTitle: 'pyro',

    nav: [
      { text: 'User Manual', link: '/manual/getting-started/installation', activeMatch: '/manual/' },
      { text: 'Plugin Reference', link: '/plugins/overview', activeMatch: '/plugins/' },
      { text: 'GitHub', link: 'https://github.com/movablecode/pyro' },
      { text: 'Releases', link: 'https://github.com/movablecode/pyro/releases/latest' },
      { text: 'Changelog', link: 'https://github.com/movablecode/pyro/blob/main/CHANGELOG.md' },
    ],

    sidebar: {
      '/manual/': [
        {
          text: 'Getting Started',
          items: [
            { text: 'Installation & Build', link: '/manual/getting-started/installation' },
            { text: 'Quick Tour', link: '/manual/getting-started/quick-tour' },
          ],
        },
        {
          text: 'Editing & Navigation',
          items: [
            { text: 'Caret & Selection', link: '/manual/editing/caret-and-selection' },
            { text: 'Multi-Cursor & Selection', link: '/manual/editing/multi-cursor' },
            { text: 'Editing Essentials', link: '/manual/editing/editing-essentials' },
            { text: 'Quick Navigation', link: '/manual/editing/navigation' },
            { text: 'Search, Replace & Wrap', link: '/manual/editing/search-and-wrap' },
            { text: 'Files, Encodings & Session', link: '/manual/editing/files-encodings-session' },
          ],
        },
        {
          text: 'FTP / SFTP Client',
          items: [
            { text: 'Setup & Sites', link: '/manual/sftp/setup' },
            { text: 'Panes & File Operations', link: '/manual/sftp/panes' },
            { text: 'Transfers, Queue & Log', link: '/manual/sftp/transfers' },
          ],
        },
        {
          text: 'Terminals',
          items: [
            { text: 'SSH Terminal: Connect, Search, Paste & Reconnect', link: '/manual/ssh/terminal' },
            { text: 'Local Terminal: Profiles & Split Panes', link: '/manual/terminal/local-terminal' },
          ],
        },
        {
          text: 'Configuration',
          items: [
            { text: 'Settings (pyro_settings.moon)', link: '/manual/configuration/settings' },
            { text: 'Keybindings (pyro_keybindings.moon)', link: '/manual/configuration/keybindings' },
            { text: 'Themes & Color Schemes', link: '/manual/configuration/themes' },
          ],
        },
        {
          text: 'Built-in Features',
          items: [
            { text: 'Built-in Plugins', link: '/manual/built-in-plugins' },
            { text: 'Shortcuts Cheat Sheet', link: '/manual/shortcuts' },
          ],
        },
      ],

      '/plugins/': [
        {
          text: 'Plugin Development',
          items: [
            { text: 'Architecture Overview', link: '/plugins/overview' },
            { text: 'Quickstart: First Plugin', link: '/plugins/quickstart' },
            { text: "What's new in 0.6", link: '/plugins/whats-new-0.6' },
          ],
        },
        {
          text: 'LuaJIT / MoonScript API',
          items: [
            { text: 'Commands & Events', link: '/plugins/api/commands' },
            { text: 'Buffer & Workspace', link: '/plugins/api/buffer-workspace' },
            { text: 'View & Theme', link: '/plugins/api/view-theme' },
            { text: 'Filesystem (pyro.fs)', link: '/plugins/api/fs' },
            { text: 'Virtual TUI (pyro.tui)', link: '/plugins/api/tui' },
            { text: 'Terminal, SSH & SFTP', link: '/plugins/api/term-ssh-sftp' },
            { text: 'Network, Bus & __FFI', link: '/plugins/api/net-bus-ffi' },
          ],
        },
        {
          text: 'Guides',
          items: [
            { text: 'TUI Kinds: Popup vs Workarea', link: '/plugins/tui-kinds' },
            { text: 'Built-in Plugin Walkthrough', link: '/plugins/examples' },
            { text: 'Example Plugin: tui-chart-demo', link: '/plugins/tui-chart-demo' },
          ],
        },
      ],
    },

    socialLinks: [
      { icon: 'github', link: 'https://github.com/movablecode/pyro' },
    ],

    search: {
      provider: 'local',
    },

    editLink: {
      pattern: 'https://github.com/movablecode/pyro/edit/main/docs/:path',
      text: 'Edit this page on GitHub',
    },

    footer: {
      message: 'Released under the Apache License 2.0.',
      copyright: 'pyro — the EDITOR for kode entertainer',
    },
  },
})
