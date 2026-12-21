import CoreGraphics
import XCTest
import LittleLawCore

final class RemoteViewportTests: XCTestCase {
    private let phone = CGSize(width: 320, height: 640)
    private let desktop = CGSize(width: 1920, height: 1080)

    func testLetterboxCannotStartPressButDragCanReachEdge() {
        let v = RemoteViewport(bounds: phone, image: desktop, zoom: 1)
        XCTAssertEqual(v.fitted, CGSize(width: 320, height: 180))
        let bar = CGPoint(x: 160, y: 10)
        XCTAssertNil(v.normalized(bar, pan: .zero))
        XCTAssertEqual(v.normalized(bar, pan: .zero, continuing: true), CGPoint(x: 0.5, y: 0))
        XCTAssertEqual(v.normalized(CGPoint(x: 320, y: 410), pan: .zero), CGPoint(x: 1, y: 1))
    }

    func testPanUsesImageAndZoom() {
        let v = RemoteViewport(bounds: phone, image: desktop, zoom: 2)
        let offset = CGSize(width: 950, height: 720)
        XCTAssertEqual(v.clamped(offset), CGSize(width: 160, height: 0))
        XCTAssertEqual(v.normalized(CGPoint(x: 0, y: 320), pan: offset), CGPoint(x: 0, y: 0.5))
        XCTAssertEqual(v.normalized(CGPoint(x: 320, y: 320), pan: offset), CGPoint(x: 0.5, y: 0.5))
        let rotated = RemoteViewport(bounds: desktop, image: phone, zoom: 2)
        XCTAssertEqual(rotated.clamped(offset), CGSize(width: 0, height: 540))
    }

    func testEmptyFrameRejectsInput() {
        let v = RemoteViewport(bounds: phone, image: .zero, zoom: 3)
        XCTAssertNil(v.normalized(.zero, pan: .zero, continuing: true))
    }
}
