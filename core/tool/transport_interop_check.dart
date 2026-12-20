// Dart gRPC 服务端 ↔ Rust transport 客户端互通实测(阶段 6 验收)。
//
// 本工具起真实 Dart 侧服务栈:Identity(自签证书)+ Store(预置
// 一个已配对 peer)+ SyncEngine + serveEngine(TLS),打印一行 JSON
// {port, fingerprint, deviceId, token, rustDeviceId} 到 stdout,
// 然后等 Rust 客户端连入 SyncService/Channel 发 Hello + Chat
// 信封;消息落库(文本 hello-from-rust)即打印 PASS 并退出 0,
// 超时退出 1。Rust 侧是 llcore 的 transport 集成测试
// dart_server_interop(环境变量门控)。
//
// 用法:
//   cd core && dart run tool/transport_interop_check.dart &
//   # 读它打印的 JSON,填环境变量后:
//   cd ../native && LL_TRANSPORT_INTEROP_ADDR=127.0.0.1:<port> \
//     LL_TRANSPORT_INTEROP_FINGERPRINT=<fingerprint> \
//     LL_TRANSPORT_INTEROP_DEVICE_ID=<rustDeviceId> \
//     LL_TRANSPORT_INTEROP_TOKEN=<token> \
//     cargo test -p llcore --test transport dart_server_interop
import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:littlelaw_core/littlelaw_core.dart';
import 'package:littlelaw_core/src/sync/sync_engine.dart';
import 'package:littlelaw_core/src/transport/transport.dart';

Future<void> main(List<String> args) async {
  const rustDeviceId = 'rust-device';
  const token = 'interop-token';
  final dir = Directory.systemTemp.createTempSync('ll_transport_interop_');
  try {
    final identity = await Identity.loadOrCreate(
      dir.path,
      deviceName: 'dart-interop',
      deviceModel: 'test',
    );
    final store = Store()..open('${dir.path}/littlelaw.db');
    store.selfDeviceId = identity.deviceId;
    // 预置已配对 peer:Rust 客户端带 ll-device-id/ll-token 连入,
    // Auth.verify 按此表校验(与真实配对后状态等价)。
    store.upsertPeer(Peer(
      deviceId: rustDeviceId,
      deviceName: 'Rust',
      platform: 'test',
      certFingerprint: 'ff' * 32,
      token: token,
      pairedAtMs: 1,
    ));
    final sync = SyncEngine(identity: identity, store: store);
    final server = await serveEngine(
      identity: identity,
      services: [sync],
      port: 0,
      address: InternetAddress.loopbackIPv4,
    );
    stdout.writeln(jsonEncode({
      'port': server.port,
      'fingerprint': identity.fingerprint,
      'deviceId': identity.deviceId,
      'rustDeviceId': rustDeviceId,
      'token': token,
    }));
    await stdout.flush();

    // 等 Rust 的 Chat 落库;SyncEngine 收到后会回 SyncAck,
    // Rust 侧据此判定互通成功,两侧结论互相印证。
    final convId = Store.convIdFor(identity.deviceId, rustDeviceId);
    final deadline = DateTime.now().add(const Duration(seconds: 60));
    var found = false;
    while (DateTime.now().isBefore(deadline)) {
      final messages = store.listMessages(convId);
      if (messages.any((m) => m.text == 'hello-from-rust')) {
        found = true;
        break;
      }
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    if (found) {
      stdout.writeln('PASS: dart server received chat from rust client');
    } else {
      stderr.writeln('FAIL: timeout waiting for rust chat');
    }
    await stdout.flush();
    await server.shutdown().timeout(const Duration(seconds: 2),
        onTimeout: () async {});
    store.dispose();
    exit(found ? 0 : 1);
  } finally {
    try {
      dir.deleteSync(recursive: true);
    } catch (_) {}
  }
}
