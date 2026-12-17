fn main() {
    println!("cargo:rerun-if-changed=native/pilot_raster.c");
    cc::Build::new().file("native/pilot_raster.c").opt_level(3).compile("pilot_raster");
    println!("cargo:rerun-if-changed=native/diff_simd.cpp");
    println!("cargo:rerun-if-changed=native/vision_ocr_mac.mm");
    println!("cargo:rerun-if-changed=native/sck_metal_mac.mm");
    println!("cargo:rerun-if-changed=native/pilot_window.mm");
    println!("cargo:rerun-if-changed=native/window_stream_mac.mm");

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
    // The SIMD translation unit uses only headers and libc. Static Linux
    // builds do not require a second C++ runtime in the guest.
    if target_env=="musl" {
        diff_build.cpp_link_stdlib(None).flag("-fno-exceptions").flag("-fno-rtti");
    }
    diff_build.compile("wmcp_diff_simd");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        println!("cargo:rerun-if-changed=native/direct_capture.h");
        println!("cargo:rerun-if-changed=native/direct_capture.m");
        cc::Build::new().file("native/direct_capture.m").flag("-fobjc-arc")
            .opt_level(3).compile("pilot_direct_capture");
        println!("cargo:rerun-if-changed=native/excel_mac.mm");
        println!("cargo:rerun-if-changed=native/launch_mac.mm");
        println!("cargo:rerun-if-changed=native/session_mac.mm");
        println!("cargo:rustc-link-lib=framework=IOKit");
        println!("cargo:rustc-link-lib=framework=AppKit");
        cc::Build::new()
            .cpp(true)
            .file("native/excel_mac.mm")
            .file("native/launch_mac.mm")
            .file("native/session_mac.mm")
            .file("native/vision_ocr_mac.mm")
            .flag("-ObjC++")
            .flag("-fobjc-arc")
            .flag("-std=c++17")
            .opt_level(3)
            .compile("wmcp_vision_ocr_mac");

        cc::Build::new()
            .cpp(true)
            .file("native/sck_metal_mac.mm")
            .file("native/pilot_window.mm")
            .file("native/window_stream_mac.mm")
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
