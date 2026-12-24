// Embeds the icon and the name that Windows shows, made by `cargo test make_icon -- --ignored`.
fn main() {
    println!("cargo:rerun-if-changed=assets/notch.res");
    println!("cargo:rustc-link-arg-bins={}/assets/notch.res", env!("CARGO_MANIFEST_DIR"));
}
