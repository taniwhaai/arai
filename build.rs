//! Links clang's runtime into macOS builds that include ONNX Runtime.
//!
//! ONNX Runtime's prebuilt macOS library calls `__isPlatformVersionAtLeast`.
//! Rust's standard library defines it, but LTO drops that definition when only
//! native code uses it (rust-lang/rust#164915), so release builds with the
//! `enrich` feature fail to link (pykeio/ort#681). Clang's runtime defines the
//! same symbol. Remove this file once either issue is fixed.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CC");

    let macos = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");
    if !macos || std::env::var_os("CARGO_FEATURE_ENRICH").is_none() {
        return;
    }
    match clang_library_dir() {
        Some(dir) => {
            println!("cargo:rustc-link-search=native={dir}/lib/darwin");
            println!("cargo:rustc-link-lib=clang_rt.osx");
        }
        None => println!("cargo:warning=clang's runtime was not found; linking may fail"),
    }
}

fn clang_library_dir() -> Option<String> {
    let clang = std::env::var("CC").unwrap_or_else(|_| "clang".to_string());
    let output = Command::new(clang)
        .arg("--print-search-dirs")
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("libraries: ="))
        .and_then(|dirs| dirs.split(':').next())
        .map(|dir| dir.trim_end_matches('/').to_string())
}
