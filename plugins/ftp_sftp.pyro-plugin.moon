{
  name: "ftp_sftp"
  version: "0.5.74"
  description: "FTP / SFTP Site Manager & Dual-Pane Client"
  author: "movablecode"
  min_pyro: "0.5.71"
  entry: "init.moon"
  vm: "main"

  activation: {
    on_command: {
      "ftp_sftp:open"
    }
  }

  commands: {
    { id: "ftp_sftp:open", desc: "FTP / SFTP: Site Manager & Dual-Pane Client" }
  }

  permissions: {
    net: true
    fs: true
  }
}
