fn main() {
    println!("cargo:rerun-if-changed=native/diff_simd.cpp");
    println!("cargo:rerun-if-changed=native/vision_ocr_mac.mm");
    println!("cargo:rerun-if-changed=native/sck_metal_mac.mm");

    let mut diff_build = cc::Build::new();
    diff_build
        .cpp(true)
        .file("native/diff_simd.cpp")
        .opt_level(3);

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "msvc" {
        diff_build.flag("/std:c++17");
    } else {
        diff_build.flag("-std=c++17");
    }
    diff_build.compile("wmcp_diff_simd");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        cc::Build::new()
            .cpp(true)
            .file("native/vision_ocr_mac.mm")
            .flag("-ObjC++")
            .flag("-fobjc-arc")
            .flag("-std=c++17")
            .opt_level(3)
            .compile("wmcp_vision_ocr_mac");

        cc::Build::new()
            .cpp(true)
            .file("native/sck_metal_mac.mm")
            .flag("-ObjC++")
            .flag("-fobjc-arc")
            .flag("-std=c++17")
            .opt_level(3)
            .compile("wmcp_sck_metal_mac");

        println!("cargo:rustc-link-lib=framework=Vision");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=ScreenCaptureKit");
        println!("cargo:rustc-link-lib=framework=Metal");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=IOSurface");
    }
}
