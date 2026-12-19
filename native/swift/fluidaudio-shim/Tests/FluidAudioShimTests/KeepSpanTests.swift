import FluidAudio
import XCTest
@testable import FluidAudioShim

final class KeepSpanTests: XCTestCase {
    private func timing(_ token: String, _ start: Double) -> TokenTiming {
        TokenTiming(token: token, tokenId: 0, startTime: start, endTime: start + 0.08, confidence: 1)
    }

    func testKeepsWholeWordsThatStartInsideTheSpan() {
        let timings = [
            timing(" Be", 0.9), timing("h", 0.9), timing("old", 1.0),
            timing(" it", 1.2), timing(",", 1.4),
            timing(" H", 3.0), timing("es", 3.1), timing("ter", 3.2),
            timing(" was", 3.6),
        ]
        let middle = KeepSpan(start: 1.1, end: 3.5).keptTimings(timings)
        XCTAssertEqual(middle.map(\.token).joined(), " it, Hester")
        let tail = KeepSpan(start: 3.0, end: nil).keptTimings(timings)
        XCTAssertEqual(tail.map(\.token).joined(), " Hester was")
    }
}
