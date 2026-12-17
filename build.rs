fn main() {
    // Build scripts run on the host, so read Cargo's target metadata rather
    // than using cfg!(target_os = ...). Cross-compiling to another OS must not
    // invoke Xcode or link macOS frameworks.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    println!("cargo:rerun-if-changed=src/audio_file.h");
    println!("cargo:rerun-if-changed=src/library_ui.h");
    println!("cargo:rerun-if-changed=src/context.h");
    for name in [
        "meetings_ui.h",
        "meeting_audio.h",
        "output.h",
        "output_ui.h",
        "capture.h",
        "media.h",
        "ducking.h",
        "spacing.h",
        "pasteboard.h",
        "shortcuts.h",
        "recording.h",
    ] {
        println!("cargo:rerun-if-changed=src/{name}");
    }
    println!("cargo:rerun-if-changed=src/intelligence.h");
    println!("cargo:rerun-if-changed=src/Cleanup.swift");

    let out = std::env::var("OUT_DIR").unwrap();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let arch = match target_arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("Unsupported macOS target architecture: {other}"),
    };
    let status = std::process::Command::new("xcrun")
        .args([
            "swiftc",
            "-module-cache-path",
            &format!("{out}/swift-cache"),
            "-target",
            &format!("{arch}-apple-macos13.0"),
            "-parse-as-library",
            "-emit-library",
            "-static",
            "src/Cleanup.swift",
            "-o",
            &format!("{out}/libcleanup.a"),
        ])
        .status()
        .expect("Xcode with the macOS 26 SDK is required");
    assert!(
        status.success(),
        "Could not build the local cleanup model bridge"
    );
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=cleanup");
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    println!("cargo:rerun-if-changed=src/mac.m");
    println!("cargo:rerun-if-changed=src/tagger.m");
    println!("cargo:rerun-if-changed=src/preferences.h");
    println!("cargo:rerun-if-changed=src/dashboard.h");
    cc::Build::new()
        .file("src/mac.m")
        .file("src/tagger.m")
        .define("VOXA_MODEL", None)
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("voxa_mac");
    for lib in [
        "Cocoa",
        "CoreML",
        "CoreMedia",
        "ScreenCaptureKit",
        "CoreAudio",
        "ServiceManagement",
        "Carbon",
        "AVFoundation",
        "AudioToolbox",
        "ApplicationServices",
    ] {
        println!("cargo:rustc-link-lib=framework={lib}");
    }
}
