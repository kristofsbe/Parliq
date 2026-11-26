//! Compiles the `os_signpost` shim (10 §2.4) on macOS; nothing on other targets.

fn main() {
    println!("cargo:rerun-if-changed=csrc/signpost.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("csrc/signpost.c")
            .flag("-Wall")
            .flag("-Werror")
            .compile("parliq_signpost");
    }
}
