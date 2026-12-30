fn main() {
    #[cfg(target_os = "macos")]
    compile_macos_avf();
}

#[cfg(target_os = "macos")]
fn compile_macos_avf() {
    println!("cargo:rerun-if-changed=src/macos_avf.m");
    println!("cargo:rerun-if-changed=src/macos_vt_h264.m");
    cc::Build::new()
        .file("src/macos_avf.m")
        .file("src/macos_vt_h264.m")
        .flag("-fobjc-arc")
        .flag("-Wno-deprecated-declarations")
        .compile("lecam_macos_avf");

    for fw in [
        "AVFoundation",
        "CoreMedia",
        "CoreVideo",
        "CoreGraphics",
        "ScreenCaptureKit",
        "VideoToolbox",
        "Foundation",
    ] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
}
