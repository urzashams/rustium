fn main() {
    // Skia binaries built with libstdc++ need it after the static archives.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-lstdc++");
    }

    // Link OSMesa for software OpenGL rendering (WebGL support)
    if cfg!(feature = "webgl-render") && cfg!(unix) {
        println!("cargo:rustc-link-lib=OSMesa");
    }
}
