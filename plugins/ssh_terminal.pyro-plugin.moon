{
  name: "ssh_terminal"
  version: "0.5.74"
  description: "SSH Terminal Manager & Quick Connect"
  author: "movablecode"
  min_pyro: "0.5.71"
  entry: "init.moon"
  vm: "main"

  activation: {
    on_command: {
      "ssh_terminal:open"
      "ssh_terminal:quick"
    }
  }

  commands: {
    { id: "ssh_terminal:open", desc: "SSH: Connect / Manage Destinations" }
    { id: "ssh_terminal:quick", desc: "SSH: Quick Connect" }
  }

  permissions: {
    net: true
    fs: true
  }
}
