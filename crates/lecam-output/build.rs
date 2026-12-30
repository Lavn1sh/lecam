fn main() {
    #[cfg(target_os = "macos")]
    compile_macos_output();
}

#[cfg(target_os = "macos")]
fn compile_macos_output() {
    println!("cargo:rerun-if-changed=src/macos_media.m");
    println!("cargo:rerun-if-changed=src/macos_syphon.m");
    cc::Build::new()
        .file("src/macos_media.m")
        .file("src/macos_syphon.m")
        .flag("-fobjc-arc")
        .flag("-Wno-deprecated-declarations")
        .compile("lecam_macos_media");

    for fw in [
        "AVFoundation",
        "AudioToolbox",
        "CoreAudio",
        "CoreMedia",
        "CoreVideo",
        "CoreFoundation",
        "Foundation",
        "IOSurface",
    ] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
}
