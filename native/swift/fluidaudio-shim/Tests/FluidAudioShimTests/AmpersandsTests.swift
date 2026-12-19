import FluidAudio
import XCTest
@testable import FluidAudioShim

final class AmpersandsTests: XCTestCase {
    private func timing(_ token: String) -> TokenTiming {
        TokenTiming(token: token, tokenId: 0, startTime: 0, endTime: 0.08, confidence: 1)
    }

    func testRestoresAmpersandsBetweenCapitalsAndDropsOtherUnknowns() {
        let timings = [" P", "<unk>", "L", " for", " ", "<unk>", "Ifa", "<unk>"].map(timing)
        let (text, restored) = Ampersands.restore(
            text: "P<unk>L for <unk>Ifa<unk>", tokenTimings: timings
        )
        XCTAssertEqual(text, "P&L for Ifa")
        XCTAssertEqual(restored.map(\.token).joined(), " P&L for Ifa")
    }
}
