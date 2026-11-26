//! macOS only: the prebuilt ONNX Runtime's Core ML provider calls
//! `__isPlatformVersionAtLeast` (an `@available` check) from clang's compiler runtime,
//! which rustc's `-nodefaultlibs` link leaves out. Link Xcode's `libclang_rt.osx.a`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = std::process::Command::new("xcrun")
        .args(["clang", "--print-resource-dir"])
        .output();
    let Ok(out) = out else {
        println!(
            "cargo:warning=xcrun not found; ORT may fail to link (__isPlatformVersionAtLeast)"
        );
        return;
    };
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let darwin = std::path::Path::new(&dir).join("lib/darwin");
    if darwin.join("libclang_rt.osx.a").exists() {
        println!("cargo:rustc-link-search=native={}", darwin.display());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    } else {
        println!(
            "cargo:warning={} has no libclang_rt.osx.a; ORT may fail to link",
            darwin.display()
        );
    }
}
