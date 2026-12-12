fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // A build script runs on the host, so the target comes from cargo, not `cfg!`.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        link_clang_rt_osx();
    }
}

/// Link clang's compiler runtime, which provides `__isPlatformVersionAtLeast`.
///
/// The static ONNX Runtime that ort-sys links guards newer CoreML APIs with
/// `@available`, which clang lowers to calls into `libclang_rt.osx.a`, and
/// rustc does not link that library (`-nodefaultlibs`). Rust's std carries a
/// weak copy of the symbol, which is why debug builds link without this, but
/// the release profile's LTO drops it, so the release worker does not link.
/// The app's build script (`src-tauri/build.rs`) does the same for ggml-metal.
fn link_clang_rt_osx() {
    let output = std::process::Command::new("clang")
        .arg("--print-resource-dir")
        .output()
        .expect("run `clang --print-resource-dir` to locate libclang_rt.osx.a");
    assert!(
        output.status.success(),
        "`clang --print-resource-dir` failed; cannot locate libclang_rt.osx.a"
    );
    let resource_dir = String::from_utf8(output.stdout).expect("clang resource dir is UTF-8");
    let darwin_dir = std::path::Path::new(resource_dir.trim()).join("lib/darwin");
    assert!(
        darwin_dir.join("libclang_rt.osx.a").exists(),
        "libclang_rt.osx.a not found in {}",
        darwin_dir.display()
    );
    println!("cargo:rustc-link-search=native={}", darwin_dir.display());
    println!("cargo:rustc-link-lib=static=clang_rt.osx");
}
