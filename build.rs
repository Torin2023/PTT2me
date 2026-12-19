fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // sherpa-onnx-sys copies dynamic libraries to the Cargo profile and
        // examples directories. Integration tests run one directory deeper.
        // The packaging script removes these development-only paths.
        println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path/..");
    }
}
