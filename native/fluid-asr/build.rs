//! Builds FluidAudio and its C-ABI shim (`../swift/fluidaudio-shim`) and links
//! them into whatever uses this crate.
//!
//! SwiftPM's static product contains the shim and FluidAudio objects.
//! The package disables unused NeMo text processing to avoid its Rust runtime.
//!
//! The Swift runtime is found through an rpath, which Cargo takes only from
//! the build script of the program itself: each program that uses this crate
//! adds `cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift` in its own.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const PACKAGE_DIR: &str = "../swift/fluidaudio-shim";
const MINIMUM_MACOS_VERSION: &str = "14.0";

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    assert_eq!(
        env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH"),
        "aarch64",
        "ServeMate supports macOS on Apple Silicon only"
    );

    for path in [
        "Package.swift",
        "Package.resolved",
        // The whole directory, so a new source file rebuilds the shim too.
        "Sources",
    ] {
        println!("cargo:rerun-if-changed={PACKAGE_DIR}/{path}");
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let package_dir = manifest_dir.join(PACKAGE_DIR);
    // A fresh cache keeps SwiftPM from retaining the previously linked NeMo
    // module after the dependency trait is disabled.
    let scratch_dir =
        PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("fluidaudio-shim-asr-build");
    let triple = format!("arm64-apple-macosx{MINIMUM_MACOS_VERSION}");

    let swift = env::var("SWIFT").unwrap_or_else(|_| "swift".into());
    let mut swift_build = Command::new(&swift);
    swift_build
        .args([
            "build",
            "--package-path",
            package_dir.to_str().expect("Swift package path is UTF-8"),
            "--configuration",
            "release",
            "--scratch-path",
            scratch_dir.to_str().expect("Swift scratch path is UTF-8"),
            "--triple",
            &triple,
        ])
        .env("MACOSX_DEPLOYMENT_TARGET", MINIMUM_MACOS_VERSION);
    let status = swift_build
        .status()
        .expect("failed to invoke SwiftPM for FluidAudio shim");
    if !status.success() {
        panic!("SwiftPM failed to build the FluidAudio shim");
    }

    // SwiftPM's output layout depends on the build system. Query it with the
    // same options used above instead of assuming a toolchain-specific path.
    let output = swift_build
        .arg("--show-bin-path")
        .output()
        .expect("failed to query SwiftPM output path");
    if !output.status.success() {
        panic!(
            "SwiftPM failed to report its output path: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let release_path = String::from_utf8(output.stdout).expect("SwiftPM output path is UTF-8");
    let release_path = release_path.trim();
    assert!(!release_path.is_empty(), "SwiftPM output path is empty");
    let release_dir = PathBuf::from(release_path);
    let library = release_dir.join("libFluidAudioShim.a");
    if !library.exists() {
        panic!("SwiftPM did not produce {}", library.display());
    }

    println!("cargo:rustc-link-search=native={}", release_dir.display());
    println!("cargo:rustc-link-lib=static=FluidAudioShim");
    println!("cargo:rustc-link-lib=c++");

    let swiftc = env::var("SWIFTC").unwrap_or_else(|_| "swiftc".into());
    let output = Command::new(&swiftc)
        .arg("-print-target-info")
        .args(["-target", &triple])
        .output()
        .expect("failed to query Swift runtime library paths");
    if !output.status.success() {
        panic!("swiftc failed to report runtime library paths");
    }
    let target_info: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("swiftc target info is JSON");
    let runtime_paths = target_info["paths"]["runtimeLibraryPaths"]
        .as_array()
        .expect("swiftc target info has runtimeLibraryPaths");
    for path in runtime_paths.iter().filter_map(|path| path.as_str()) {
        if Path::new(path).exists() {
            println!("cargo:rustc-link-search=native={path}");
        }
    }
}
