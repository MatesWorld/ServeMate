//! Puts transcribe.cpp's shared libraries beside the server's binary: the
//! library, ggml, and the backend modules it picks at runtime (a CPU module
//! per instruction set, and Vulkan where built). transcribe.cpp loads the
//! modules from its own library's folder, so the binary and these files
//! travel together: to ship the server, ship the whole folder. On macOS
//! llama.cpp's Metal shaders go there too.

use std::path::PathBuf;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    // OUT_DIR sits somewhere under <target>/<profile>/build; how deep depends
    // on the cargo version.
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let beside_binary = out_dir
        .ancestors()
        .find(|folder| folder.file_name().is_some_and(|name| name == "build"))
        .and_then(|build| build.parent())
        .expect("the profile folder")
        .to_path_buf();
    // Inside an app that bundles the server, the server uses the app's copy
    // of these files. On Windows the app keeps them beside the binary. On
    // Linux an app may keep them in a folder of its own under `lib`: it
    // names that folder at build time in `SERVEMATE_APP_LIB_DIR`, such as
    // `TalkMate` for `$ORIGIN/../lib/TalkMate`. On macOS an app keeps them
    // in its bundle's `Frameworks`.
    match target_os.as_str() {
        "linux" => {
            let mut rpath = vec!["$ORIGIN".to_string()];
            if let Some(folder) = app_lib_dir() {
                rpath.push(format!("$ORIGIN/../lib/{folder}"));
            }
            rpath.push("$ORIGIN/../lib".to_string());
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", rpath.join(":"));
            // llama.cpp links its own ggml statically. Keep the binary from
            // exporting it, or libtranscribe's ggml calls would bind to that copy.
            println!("cargo:rustc-link-arg=-Wl,--exclude-libs,ALL");
        }
        "macos" => {
            println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
            // The Swift runtime of the FluidAudio shim, which `fluid-asr` links.
            println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
            stage_metal_libraries(&beside_binary);
            println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        }
        _ => {}
    }
    // Metal and the CPU are built into ggml on macOS, so it has no modules.
    let folders: &[&str] = if target_os == "macos" {
        &["DEP_TRANSCRIBE_CPP_RUNTIME_DIR"]
    } else {
        &[
            "DEP_TRANSCRIBE_CPP_RUNTIME_DIR",
            "DEP_TRANSCRIBE_CPP_MODULE_DIR",
        ]
    };
    for variable in folders {
        println!("cargo:rerun-if-env-changed={variable}");
        let folder = PathBuf::from(
            std::env::var_os(variable)
                .unwrap_or_else(|| panic!("transcribe-cpp did not report {variable}")),
        );
        let entries = std::fs::read_dir(&folder)
            .unwrap_or_else(|error| panic!("{variable}: read {}: {error}", folder.display()));
        for path in entries.flatten().map(|entry| entry.path()) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let wanted = match target_os.as_str() {
                "windows" => name.ends_with(".dll"),
                "macos" => is_library(&name, ".dylib"),
                _ => is_library(&name, ".so"),
            };
            if wanted {
                // A versioned library is a chain of links to one file; a copy
                // under each name keeps every name the loader may ask for.
                std::fs::copy(&path, beside_binary.join(&name))
                    .unwrap_or_else(|error| panic!("copy {}: {error}", path.display()));
            }
        }
    }
}

/// Puts llama.cpp's compiled Metal shaders beside the binary, where it loads
/// them from. The repository's Cargo settings build them (see
/// `.cargo/config.toml`); without them no text model starts on a Mac. A build
/// with other settings carries the shaders' source inside llama.cpp and has
/// no files to copy.
fn stage_metal_libraries(beside_binary: &std::path::Path) {
    println!("cargo:rerun-if-env-changed=DEP_LLAMA_GGML_CMAKE_DIR");
    // lib/cmake inside llama.cpp's install folder.
    let Some(cmake_dir) = std::env::var_os("DEP_LLAMA_GGML_CMAKE_DIR").map(PathBuf::from) else {
        return;
    };
    let Some(install) = cmake_dir.ancestors().nth(2) else {
        return;
    };
    for name in ["default.metallib", "ggml-tensor.metallib"] {
        let source = install.join("bin").join(name);
        println!("cargo:rerun-if-changed={}", source.display());
        if source.is_file() {
            std::fs::copy(&source, beside_binary.join(name))
                .unwrap_or_else(|error| panic!("copy {}: {error}", source.display()));
        }
    }
}

/// The folder under `lib` where the app that bundles the server keeps its
/// speech library on Linux (see `main`), when the build names one. One plain
/// folder name: a path or an rpath list there would point the loader
/// elsewhere.
fn app_lib_dir() -> Option<String> {
    // `SERVERMATE_APP_LIB_DIR` is its name from before the rename.
    let folder = ["SERVEMATE_APP_LIB_DIR", "SERVERMATE_APP_LIB_DIR"]
        .into_iter()
        .find_map(|name| {
            println!("cargo:rerun-if-env-changed={name}");
            std::env::var(name)
                .ok()
                .filter(|folder| !folder.trim().is_empty())
        })?;
    let folder = folder.trim();
    let plain = folder != "."
        && folder != ".."
        && folder
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    assert!(
        plain,
        "SERVEMATE_APP_LIB_DIR must be one folder name, such as TalkMate: {folder:?}"
    );
    Some(folder.to_string())
}

fn is_library(name: &str, extension: &str) -> bool {
    (name.starts_with("libtranscribe") || name.starts_with("libggml")) && name.contains(extension)
}
