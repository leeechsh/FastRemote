import XCTest
@testable import UulanAppleCore

final class StatsTextTests: XCTestCase {
    private func text(path: String) -> String {
        ViewerStatsFormatter.format(width: 2144, height: 1206, hevc: true, chroma444: false, fps: 60, rttUs: 38_000, mbps: 4.2, path: path)
    }

    func testPathFollowsTheRTT() {
        XCTAssertTrue(text(path: "中继").hasSuffix("60 fps · RTT 38 ms 中继 · 4.2 Mbit/s"))
        XCTAssertTrue(text(path: "").hasSuffix("60 fps · RTT 38 ms · 4.2 Mbit/s"))
    }
}
