import XCTest
import LittleLawCore

final class RemoteInputRouteTests: XCTestCase {
    var paired = RemoteStateInfo.idle
    var temporary = PublicRemoteState.idle

    override func setUp() {
        super.setUp()
        paired.state = "active"
        paired.role = "controller"
        paired.peerId = "desktop"
        temporary.controllerState = "active"
        temporary.controllerTarget = "123456789"
    }

    func route(_ kind: String) -> RemoteInputRoute? {
        RemoteInputRoute(paired: paired, temporary: temporary, kind: kind)
    }

    func testNoFallbackToUnrelatedTemporaryConnection() {
        paired.grantedClipboard = true
        XCTAssertEqual(route("clipboard"), .paired("desktop"))
        XCTAssertNil(route("pointerDown"))
        paired.role = "host"
        XCTAssertNil(route("clipboard"))
        paired.state = "requesting"
        XCTAssertNil(route("clipboard"))
    }

    func testChangingTargetsInvalidatesQueuedRoute() {
        paired.grantedInput = true
        let first = route("keyDown")
        XCTAssertEqual(first, .paired("desktop"))
        paired.peerId = "laptop"
        XCTAssertNotEqual(first, route("keyDown"))
        paired = .idle
        XCTAssertEqual(route("keyDown"), .temporary("123456789"))
        temporary.controllerState = "done"
        XCTAssertNil(route("keyDown"))
    }

    func testClipboardNeedsOwnGrant() {
        paired.grantedInput = true
        XCTAssertNil(route("clipboard"))
        paired.grantedClipboard = true
        paired.grantedInput = false
        XCTAssertEqual(route("clipboard"), .paired("desktop"))
        XCTAssertNil(route("annotation"))
    }

    func testQueueDoesNotMeanDelivered() {
        XCTAssertEqual(RemoteInputResult(response: .null), .failed)
        var reply: [String: JSONValue] = ["ok": .bool(true), "sent": .number(1), "transportRouted": .bool(false)]
        XCTAssertEqual(RemoteInputResult(response: .object(reply)), .queued)
        reply["transportRouted"] = .bool(true)
        XCTAssertEqual(RemoteInputResult(response: .object(reply)), .sent)
    }
}
