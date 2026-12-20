import Foundation
import XCTest
@testable import LittleLawCore

/// 骨架单测：只测不依赖网络/真机的部分（错误码映射、ABI、内存引擎）。
/// 未验证：编写环境无 Swift，未运行过。首次在 Mac 上
/// `LIBRARY_PATH=... swift test` 时先修链接，再看断言。
final class EngineTests: XCTestCase {
    func testErrorCodeMapping() {
        XCTAssertNil(LlcoreError(code: 0))
        XCTAssertEqual(LlcoreError(code: 1), .invalidSignature)
        XCTAssertEqual(LlcoreError(code: -1), .invalidArgument)
        XCTAssertEqual(LlcoreError(code: -2), .authenticationFailed)
        XCTAssertEqual(LlcoreError(code: -5), .invalidFormat)
        XCTAssertEqual(
            LlcoreError(code: -6, needed: 4096), .bufferTooSmall(needed: 4096))
        XCTAssertEqual(LlcoreError(code: -7), .storeFailure)
        XCTAssertEqual(LlcoreError(code: -99), .unknown(code: -99))
    }

    func testABIVersionMatchesWrapper() {
        XCTAssertEqual(
            LittleLawEngine.abiVersion, LittleLawEngine.expectedABIVersion)
    }

    /// 临时目录建引擎 -> engine.info -> close 后调用抛 engineClosed。
    /// 依赖 libllcore.a 已链接（build.sh core + LIBRARY_PATH）。
    func testEngineInfoAndClose() async throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("littlelaw-apple-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let engine = try LittleLawEngine(dataDirectory: directory)
        let info = try await engine.info()
        XCTAssertFalse(info.deviceId.isEmpty)
        XCTAssertEqual(info.fingerprint.count, 64)

        let peers = try await engine.allPeers()
        XCTAssertTrue(peers.isEmpty)

        engine.close()
        do {
            _ = try await engine.info()
            XCTFail("close 后调用应抛 engineClosed")
        } catch let error as LlcoreError {
            XCTAssertEqual(error, .engineClosed)
        }
    }

    /// transport config 字段逐字对 llcore.h：默认启用、空 URL 省略。
    func testTransportConfigObject() {
        let defaults = TransportSettings().configObject()
        XCTAssertEqual(defaults["enabled"], .bool(true))
        XCTAssertEqual(defaults["discoveryEnabled"], .bool(true))
        XCTAssertEqual(defaults["grpcPort"], .number(47520))
        XCTAssertEqual(defaults["discoveryPort"], .number(47521))
        XCTAssertNil(defaults["rendezvousUrl"])

        let withRelay = TransportSettings(
            enabled: true, discoveryEnabled: false,
            rendezvousUrl: "  wss://relay.example.com/ws ").configObject()
        XCTAssertEqual(withRelay["discoveryEnabled"], .bool(false))
        XCTAssertEqual(
            withRelay["rendezvousUrl"], .string("wss://relay.example.com/ws"))
    }

    func testTransportValidationAndPersistence() throws {
        XCTAssertNil(TransportSettings().validationError())
        XCTAssertNil(
            TransportSettings(rendezvousUrl: "wss://relay.example.com")
                .validationError())
        XCTAssertNotNil(
            TransportSettings(rendezvousUrl: "https://relay.example.com")
                .validationError())
        XCTAssertNotNil(
            TransportSettings(rendezvousUrl: "wss://").validationError())

        let suite = "littlelaw-transport-test-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        // 未写过时默认启用，不能被 bool(forKey:) 读成 false。
        XCTAssertTrue(TransportSettings.load(from: defaults).enabled)
        TransportSettings(
            enabled: false, discoveryEnabled: false,
            rendezvousUrl: "wss://relay.example.com/ws").save(to: defaults)
        let loaded = TransportSettings.load(from: defaults)
        XCTAssertFalse(loaded.enabled)
        XCTAssertFalse(loaded.discoveryEnabled)
        XCTAssertEqual(loaded.rendezvousUrl, "wss://relay.example.com/ws")
    }

    func testJSONValueRoundTrip() throws {
        let value = JSONValue.object([
            "method": .string("engine.info"),
            "nowMs": .number(123),
            "flag": .bool(true),
            "items": .array([.null, .string("x")]),
        ])
        let data = try JSONEncoder().encode(value)
        let decoded = try JSONDecoder().decode(JSONValue.self, from: data)
        XCTAssertEqual(decoded, value)
        XCTAssertEqual(decoded["method"]?.stringValue, "engine.info")
    }
}
