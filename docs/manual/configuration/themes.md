# Themes & Color Schemes

`pyro` separates **UI Themes** (`.pyro-theme.moon` for window chrome, sidebar, tabs, overlays) from **Syntax Color Schemes** (`.tmTheme` for `syntect` highlighting palettes).

![Theme and color scheme comparison](/screenshots/themes.png)

## Configuring in `pyro_settings.moon`

```moonscript
{
  color_scheme: "base16-ocean.dark"
  theme: "Pyro Dark"
}
```

## Theme Discovery Tiers

Custom `.pyro-theme.moon` UI themes and `.tmTheme` syntax files are discovered from `themes/` as well as `themes/` subdirectories inside `plugins/local/`, `plugins/installed/`, and `plugins/builtin/`.

## Switching Dynamically via Lua / Plugins

Plugins and scripts can inspect or switch themes at runtime using `pyro.theme`:

- `pyro.theme.list_ui_themes()` / `pyro.theme.get_ui_theme()` / `pyro.theme.set_ui_theme(name)`
- `pyro.theme.list_schemes()` / `pyro.theme.get_color_scheme()` / `pyro.theme.set_color_scheme(name)`

See the [View & Theme API Reference](/plugins/api/view-theme) for details.
