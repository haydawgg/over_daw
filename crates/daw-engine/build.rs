fn main() {
    println!("cargo:rustc-check-cfg=cfg(plugin_bridge)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    if matches!(
        (os.as_str(), arch.as_str()),
        ("windows", "x86_64") | ("macos", "aarch64")
    ) {
        println!("cargo:rustc-cfg=plugin_bridge");
    }
}
