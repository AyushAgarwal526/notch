// Hardens library loading, and embeds the icon and name that Windows shows, made by `cargo test make_icon -- --ignored`.
fn main() {
    println!("cargo:rerun-if-changed=assets/notch.res");
    // Load Windows' libraries only from System32, never one that was put next to the program.
    println!("cargo:rustc-link-arg-bins=-Xlink=-dependentloadflag:0x800");
    println!("cargo:rustc-link-arg-bins={}/assets/notch.res", env!("CARGO_MANIFEST_DIR"));
}
