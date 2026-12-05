{
  name: "tui_chart_demo"
  version: "0.5.74"
  description: "TUI Chart Demo: fake-quote Workarea TUI (cell table, truecolor) + pixel-layer chart"
  author: "movablecode"
  min_pyro: "0.5.115"
  entry: "init.moon"
  vm: "main"

  activation: {
    on_command: {
      "tui_chart_demo:open"
    }
  }

  commands: {
    { id: "tui_chart_demo:open", desc: "Plugins: TUI Chart Demo (fake quote board)" }
  }
}
