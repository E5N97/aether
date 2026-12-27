//! Builds the Swift half (native/*.swift: ScreenCaptureKit, VideoToolbox, CGEvent) into a static
//! library and links it with the Swift runtime and Apple's frameworks. Nothing on other platforms.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=native");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let lib = out.join("libaether_mac.a");
    let native = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("native");
    let mut sources: Vec<PathBuf> = std::fs::read_dir(&native).unwrap().filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "swift")).collect();
    sources.sort();
    let status = Command::new("xcrun")
        .args(["swiftc", "-O", "-swift-version", "5", "-parse-as-library", "-emit-library", "-static",
               "-module-name", "AetherMac", "-target", "arm64-apple-macos14.0", "-import-objc-header"])
        .arg(native.join("CGVirtualDisplay.h"))
        .arg("-o")
        .arg(&lib)
        .args(&sources)
        .status()
        .expect("run swiftc");
    assert!(status.success(), "swiftc failed");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=aether_mac");
    // The Swift runtime: the OS copy at run time, the toolchain's for linking.
    let tc = String::from_utf8(Command::new("xcrun").args(["--find", "swiftc"]).output().unwrap().stdout).unwrap();
    let tc = PathBuf::from(tc.trim()).parent().unwrap().parent().unwrap().join("lib/swift/macosx");
    println!("cargo:rustc-link-search=native={}", tc.display());
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    // This crate's own tests look for it there, too (the host: host/cli/build.rs).
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    for f in ["ScreenCaptureKit", "VideoToolbox", "CoreMedia", "CoreVideo", "CoreGraphics", "AppKit",
              "ApplicationServices", "Foundation", "AudioToolbox", "IOSurface", "ServiceManagement", "CoreAudio", "IOKit"] {
        println!("cargo:rustc-link-lib=framework={f}");
    }
}
