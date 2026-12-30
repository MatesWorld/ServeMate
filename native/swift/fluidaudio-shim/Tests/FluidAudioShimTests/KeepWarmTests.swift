import XCTest
@testable import FluidAudioShim

final class KeepWarmTests: XCTestCase {
    func testKeepingAColdPackageWarmSkipsLoading() async throws {
        let runtime = ShimRuntime()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let folder = ModelLayout(modelsDirectory: root).asrDirectory
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        // The folder exists but cannot load. Only an explicit preparation should try.
        try await runtime.keepWarm(directory: folder)
        do {
            try await runtime.prewarm(model: .fluidSpeechPro, directory: folder)
            XCTFail("An empty CoreML package loaded")
        } catch {}
    }
}
