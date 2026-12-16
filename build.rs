fn main() {
    println!("cargo:rerun-if-changed=assets/PowerDeck.ico");
    println!("cargo:rerun-if-changed=assets/PowerDeck.manifest");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/PowerDeck.ico");
        res.set_manifest_file("assets/PowerDeck.manifest");
        res.set("ProductName", "PowerDeck");
        res.set("FileDescription", "PowerDeck Wireless Device Battery Monitor");
        res.set("LegalCopyright", "PowerDeck");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resources: {err}");
        }
    }
}
