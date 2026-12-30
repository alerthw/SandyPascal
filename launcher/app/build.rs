#![allow(dead_code)]
extern crate self as larp_game;
#[path="../../runtime/crates/larp-game/src/settings.rs"] mod settings;
#[path="../../runtime/crates/larp-hle/src/settings/file.rs"] mod file;
fn definitions() -> impl Iterator<Item = &'static settings::Setting> {
    settings::SETTINGS.iter()
}
fn main() {
    println!("cargo:rerun-if-changed=../ui/en.json");
    println!("cargo:rerun-if-changed=../../runtime/crates/larp-game/src/settings.rs");
    println!("cargo:rerun-if-changed=../../runtime/crates/larp-hle/src/settings/file.rs");
    let defaults = file::default_text();
    std::fs::write(std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("f10.ini"),defaults).unwrap();
    println!("cargo:rerun-if-changed=../assets/icon.ico");
    println!("cargo:rerun-if-changed=../assets/sunset-mark.png");
    println!("cargo:rerun-if-changed=../assets/sunset.png");
    println!("cargo:rerun-if-changed=../ui/index.html");
    println!("cargo:rerun-if-changed=../ui/styles.css");
    println!("cargo:rerun-if-changed=../ui/app.js");

    #[cfg(target_os = "windows")]
    {
        println!("cargo:rustc-link-lib=advapi32");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../assets/icon.ico");
        res.set("ProductName", "SandyPascal Studio");
        res.set("FileDescription", "SandyPascal Compatibility Runtime Launcher");
        res.set("LegalCopyright", "SandyPascal (GPL-3.0-or-later)");
        let _ = res.compile();
    }
}
