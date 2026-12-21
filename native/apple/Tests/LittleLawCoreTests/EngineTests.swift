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

        // 关 transport：单测不绑端口、不起真节点。
        let engine = try LittleLawEngine(
            dataDirectory: directory,
            transport: TransportSettings(enabled: false, rendezvousUrl: ""))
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

    /// transport config 字段逐字对 llcore.h：默认启用、
    /// 默认预填官方中转；主动清空时空 URL 省略不传。
    func testTransportConfigObject() {
        let defaults = TransportSettings().configObject()
        XCTAssertEqual(defaults["enabled"], .bool(true))
        XCTAssertEqual(defaults["discoveryEnabled"], .bool(true))
        XCTAssertEqual(defaults["grpcPort"], .number(47520))
        XCTAssertEqual(defaults["discoveryPort"], .number(47521))
        // 接收文件默认明文：显式传 false，不靠内核缺省；
        // 只有显式开启保险库才传 true。
        XCTAssertEqual(defaults["encryptFilesAtRest"], .bool(false))
        XCTAssertEqual(
            TransportSettings(encryptReceivedFiles: true)
                .configObject()["encryptFilesAtRest"],
            .bool(true))
        XCTAssertEqual(
            defaults["rendezvousUrl"],
            .string(TransportSettings.defaultRendezvousUrl))
        XCTAssertNil(
            TransportSettings(rendezvousUrl: "").configObject()["rendezvousUrl"])
        // wss 默认中转必须带系统信任锚 PEM（iOS 无 CA 文件，
        // 不注入内核 rustls 无根可验、中转必挂）；清空/ws 明文不带。
        guard case .string(let pem)? = defaults["rendezvousRootCertsPem"] else {
            return XCTFail("wss config 缺 rendezvousRootCertsPem")
        }
        XCTAssertTrue(pem.contains("-----BEGIN CERTIFICATE-----"))
        XCTAssertNil(
            TransportSettings(rendezvousUrl: "")
                .configObject()["rendezvousRootCertsPem"])
        XCTAssertNil(
            TransportSettings(rendezvousUrl: "ws://relay.example.com/ws")
                .configObject()["rendezvousRootCertsPem"])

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
        // 未写过时默认启用，不能被 bool(forKey:) 读成 false；
        // 中转预填官方默认。
        XCTAssertTrue(TransportSettings.load(from: defaults).enabled)
        // 未显式开启过保险库 = 明文保存。
        XCTAssertFalse(
            TransportSettings.load(from: defaults).encryptReceivedFiles)
        XCTAssertEqual(
            TransportSettings.load(from: defaults).rendezvousUrl,
            TransportSettings.defaultRendezvousUrl)
        // 主动清空保存后尊重空值，不再填回。
        TransportSettings(rendezvousUrl: "").save(to: defaults)
        XCTAssertEqual(TransportSettings.load(from: defaults).rendezvousUrl, "")
        TransportSettings(
            enabled: false, discoveryEnabled: false,
            rendezvousUrl: "wss://relay.example.com/ws",
            encryptReceivedFiles: true).save(to: defaults)
        let loaded = TransportSettings.load(from: defaults)
        XCTAssertFalse(loaded.enabled)
        XCTAssertTrue(loaded.encryptReceivedFiles)
        XCTAssertFalse(loaded.discoveryEnabled)
        XCTAssertEqual(loaded.rendezvousUrl, "wss://relay.example.com/ws")
    }

    /// 公网远控/通话/帧状态解析（形状对 facade_ffi.rs 与约定段）。
    func testRemoteSessionUsesNegotiatedPermissions() {
        for role in ["controller", "host"] {
            let info = RemoteStateInfo(raw: .object([
                "role": .string(role), "state": .string("active"),
                "capability": .string("fullControl"),
                role + "Session": .object([
                    "capability": .string("viewOnly"),
                    "permissions": .object(["input": .bool(false), "clipboard": .bool(true),
                                            "file": .bool(false), "annotate": .bool(true)])
                ])
            ]))
            XCTAssertEqual(info.grantedInput, false)
            XCTAssertEqual(info.grantedClipboard, true)
            XCTAssertEqual(info.grantedFile, false)
            XCTAssertEqual(info.grantedAnnotation, true)
        }
        let pending = RemoteStateInfo(raw: .object(["pendingRequest": .object([
            "requestKey": .string("18446744073709551615"),
            "requestedPermissions": .object(["input": .bool(true)])
        ])]))
        XCTAssertEqual(pending.requestKey, "18446744073709551615")
        XCTAssertEqual(pending.requested?.input, true)
        XCTAssertEqual(pending.requested?.file, false)
    }

    func testRemotePublicAndCallParsing() {
        let publicState = PublicRemoteState(raw: .object([
            "publicId": .string("123 456 789"),
            "hostState": .string("waiting"),
            "codeIssued": .bool(true),
            "requireClickConfirm": .bool(true),
            "controllerState": .string("idle"),
            "auditCount": .number(2),
        ]))
        XCTAssertEqual(publicState.publicId, "123 456 789")
        XCTAssertEqual(publicState.hostState, "waiting")
        XCTAssertTrue(publicState.codeIssued)
        XCTAssertEqual(publicState.auditCount, 2)

        let call = CallStateInfo(raw: .object([
            "state": .string("active"),
            "peerId": .string("peer-1"),
            "video": .bool(true),
        ]))
        XCTAssertEqual(call.state, "active")
        XCTAssertTrue(call.video)

        // 归一化坐标小数不能被 intValue 截断。
        XCTAssertEqual(JSONValue.number(0.25).doubleValue, 0.25)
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
