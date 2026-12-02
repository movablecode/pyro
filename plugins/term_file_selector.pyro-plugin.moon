{
  name: "term_file_selector"
  version: "0.5.74"
  description: "MDIR-style TUI file and folder selector"
  author: "movablecode"
  min_pyro: "0.5.71"
  entry: "init.moon"
  vm: "main"

  activation: {
    on_command: {
      "term_file_selector:open"
      "term_file_selector:open_window"
      "term_file_selector:open_folder"
    }
  }

  commands: {
    { id: "term_file_selector:open", desc: "MDIR: Open File (TUI Selector)" }
    { id: "term_file_selector:open_window", desc: "MDIR: Open File (Independent TUI Window)" }
    { id: "term_file_selector:open_folder", desc: "MDIR: Add Folder to Project (TUI Selector)" }
  }

  permissions: {
    fs: true
  }
}
