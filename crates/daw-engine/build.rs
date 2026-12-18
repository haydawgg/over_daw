fn main() {
    println!("cargo:rustc-check-cfg=cfg(plugin_bridge)");
    println!("cargo:rustc-check-cfg=cfg(lv2_host)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").expect("cargo sets CARGO_CFG_TARGET_OS");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").expect("cargo sets CARGO_CFG_TARGET_ARCH");
    if matches!(
        (os.as_str(), arch.as_str()),
        ("windows", "x86_64") | ("macos", "aarch64")
    ) {
        println!("cargo:rustc-cfg=plugin_bridge");
    }
    // LV2 hosting: Linux only, and only with the `lv2` feature (on by
    // default). See docs/linux-plugins.md.
    if os == "linux" && std::env::var_os("CARGO_FEATURE_LV2").is_some() {
        println!("cargo:rustc-cfg=lv2_host");
    }
}
