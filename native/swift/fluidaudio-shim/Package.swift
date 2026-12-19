// swift-tools-version: 6.2
import PackageDescription

// Static-library shim exposing FluidAudio (CoreML Parakeet) to Rust over a
// C ABI. Built by native/fluid-asr/build.rs via `swift build` and linked
// into ServeMate.
let package = Package(
    name: "FluidAudioShim",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "FluidAudioShim", type: .static, targets: ["FluidAudioShim"])
    ],
    dependencies: [
        // ASR needs no NeMo text normalization. Disabling it avoids linking a
        // second Rust runtime and requires Swift 6.2 or newer.
        .package(url: "https://github.com/FluidInference/FluidAudio", exact: "0.17.7", traits: [])
    ],
    targets: [
        .target(
            name: "FluidAudioShim",
            dependencies: [.product(name: "FluidAudio", package: "FluidAudio")],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        .testTarget(
            name: "FluidAudioShimTests",
            dependencies: ["FluidAudioShim"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
    ]
)
