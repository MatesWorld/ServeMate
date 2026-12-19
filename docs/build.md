# Build and test ServeMate

## Prerequisites

Install [Git](https://git-scm.com/downloads), [stable Rust with Cargo](https://rustup.rs/) and [CMake](https://cmake.org/download/). Use the stable toolchain selected by this repository. Nightly can enable a pairing dependency affected by [RUSTSEC-2026-0620](https://rustsec.org/advisories/RUSTSEC-2026-0620.html).

### Windows x64

1. Install [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/) with **Desktop development with C++**, the Windows SDK and **C++ CMake tools for Windows**. The CMake tools include Ninja.
2. Install the [Vulkan SDK](https://vulkan.lunarg.com/sdk/home#windows). Open Developer PowerShell for Visual Studio with the x64 toolchain. Run `ninja --version` and `glslc --version` to check both tools.
3. Use short paths for both dependency downloads and build files. The llama.cpp checkout and generated shaders can exceed the Windows path limit. Choose writable folders and keep the Cargo home path as short as `C:\sm`. Set these variables in each build terminal.

```powershell
$env:CMAKE_GENERATOR = "Ninja"
$env:CARGO_HOME = "C:\sm"
$env:CARGO_TARGET_DIR = "C:\sm-build"
```

### macOS

Install Xcode 26 or later for Swift 6.2 and the macOS SDK. Open Xcode once to finish setup. Install the Metal compiler if `xcrun -sdk macosx metal --version` fails.

```sh
xcodebuild -downloadComponent MetalToolchain
```

### Linux

On Ubuntu, install the C++ toolchain, build dependencies and a Vulkan driver. These commands use Mesa. If your hardware needs a different driver, install that driver instead.

```sh
sudo apt update
sudo apt install build-essential cmake git curl pkg-config libssl-dev perl mesa-vulkan-drivers
```

Install the [Vulkan SDK](https://vulkan.lunarg.com/sdk/home#linux). If you use the SDK archive, run `source setup-env.sh` from its extracted directory in each build shell. Check that `glslc --version` works.

## Build and run

Follow the [quick start](../README.md#quick-start) to get the source. The first build downloads public dependencies and compiles the native speech and text engines. The settings page is included. No TalkMate checkout, signing key or Bun installation is required.

From the ServeMate folder, build and start the server.

```sh
cargo build --locked
cargo run --locked
```

[Check the connection](../README.md#connect-your-first-client) before downloading a model. If another instance is running, use a separate data folder and port for testing. For example, run `cargo run --locked -- serve --home ../servemate-test-home --port 47801` and use that port for your requests. Keep the data folder outside any files you share.

## Run the tests

```sh
cargo fmt --check
cargo test --locked
```

The default suite skips tests that require a real model, account or credential store. On macOS, also test the speech adapter.

```sh
cargo test --locked -p fluid-asr
swift test --package-path native/swift/fluidaudio-shim --configuration release
```

## Optimised build

Run `cargo build --release --locked`. Keep the native libraries and Metal shaders beside the executable. The default output is `target/release/servemate`. With the Windows settings above it is `C:\sm-build\release\servemate.exe`.

On Linux, if an app places the shared speech libraries under `lib/<app>`, set `SERVEMATE_APP_LIB_DIR` to the name of that subfolder at build time (`SERVERMATE_APP_LIB_DIR` also works). The binary also checks beside itself and in `../lib`.

Official standalone downloads must include the [licence](../LICENSE) and applicable [third-party notices](../README.md#licence). Link to the same licence on the download page.

## Rebuild the settings page

Only changes to the settings page need [Bun](https://bun.com/). From the ServeMate folder, rebuild the embedded `src/page.html` before compiling Rust.

```sh
cd web
bun install --frozen-lockfile
bun run build
cd ..
```
