fn main() {
    println!("cargo:rerun-if-changed=assets/pyro.ico");
    println!("cargo:rerun-if-changed=vendor/lpeg");
    println!("cargo:rerun-if-changed=vendor/lua_inc");

    // Compile embedded LPeg C library for MoonScript parser
    cc::Build::new()
        .include("vendor/lua_inc")
        .file("vendor/lpeg/lpcap.c")
        .file("vendor/lpeg/lpcode.c")
        .file("vendor/lpeg/lpcset.c")
        .file("vendor/lpeg/lpprint.c")
        .file("vendor/lpeg/lptree.c")
        .file("vendor/lpeg/lpvm.c")
        .warnings(false)
        .compile("lpeg");

    #[cfg(target_os = "windows")]
    {
        if std::path::Path::new("assets/pyro.ico").exists() {
            let mut res = winres::WindowsResource::new();
            res.set_icon("assets/pyro.ico");
            if let Err(e) = res.compile() {
                println!("cargo:warning=Failed to embed Windows icon: {e}");
            }
        }
    }
}
