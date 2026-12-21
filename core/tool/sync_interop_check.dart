// Rust sync 引擎 ↔ Dart SyncEngine 双向互通实测(阶段 4 验收)。
//
// 用 dart:ffi 加载 native/target/debug/libllcore.so:
//  1) Rust 引擎 sendText 产出的信封字节 → Dart SyncEngine 应用,
//     消息落库、游标推进、ACK 回 Rust 后标送达+ops 压缩;
//  2) Dart SyncEngine sendText 信封 → Rust handleIncoming 应用,
//     Rust store 查到消息、游标推进;
//  3) Dart Hello(cursor) → Rust 重放 ops → Dart 应用补齐。
//
// 用法:先 cargo build -p llcore,再
//   cd core && dart run tool/sync_interop_check.dart
//     tool/sync_interop_check.dart [libllcore.so 路径]
import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:fixnum/fixnum.dart' show Int64;
import 'package:littlelaw_core/littlelaw_core.dart';
import 'package:littlelaw_core/src/generated/littlelaw.pb.dart' as pb;
import 'package:littlelaw_core/src/sync/sync_engine.dart';

typedef _OpenC = Int32 Function(Pointer<Uint8>, Size, Pointer<Pointer<Void>>);
typedef _OpenD = int Function(Pointer<Uint8>, int, Pointer<Pointer<Void>>);
typedef _CreateC = Int32 Function(
    Pointer<Void>, Pointer<Uint8>, Size, Pointer<Pointer<Void>>);
typedef _CreateD = int Function(
    Pointer<Void>, Pointer<Uint8>, int, Pointer<Pointer<Void>>);
typedef _CallC = Int32 Function(
    Pointer<Void>, Pointer<Uint8>, Size, Pointer<Uint8>, Size, Pointer<Size>);
typedef _CallD = int Function(
    Pointer<Void>, Pointer<Uint8>, int, Pointer<Uint8>, int, Pointer<Size>);
typedef _CloseC = Void Function(Pointer<Void>);
typedef _CloseD = void Function(Pointer<Void>);

late final _OpenD _storeOpen;
late final _CreateD _syncCreate;
late final _CallD _storeCall;
late final _CallD _syncCall;
late final _CloseD _storeClose;
late final _CloseD _syncClose;

Pointer<Uint8> _bytes(List<int> data) {
  final p = calloc<Uint8>(data.isEmpty ? 1 : data.length);
  if (data.isNotEmpty) p.asTypedList(data.length).setAll(0, data);
  return p;
}

Map<String, dynamic> _call(_CallD f, Pointer<Void> handle, Object req) {
  final reqBytes = utf8.encode(jsonEncode(req));
  final reqPtr = _bytes(reqBytes);
  final outLen = calloc<Size>();
  try {
    var code = f(handle, reqPtr, reqBytes.length, nullptr, 0, outLen);
    if (code != -6) throw StateError('probe code=$code req=$req');
    final cap = outLen.value;
    final out = calloc<Uint8>(cap == 0 ? 1 : cap);
    try {
      code = f(handle, reqPtr, reqBytes.length, out, cap, outLen);
      if (code != 0) throw StateError('call code=$code req=$req');
      final text = utf8.decode(out.asTypedList(outLen.value));
      final decoded = jsonDecode(text);
      return decoded is Map<String, dynamic> ? decoded : {'value': decoded};
    } finally {
      calloc.free(out);
    }
  } finally {
    calloc.free(reqPtr);
    calloc.free(outLen);
  }
}

void check(bool ok, String what) {
  if (!ok) throw StateError('interop check failed: $what');
  stdout.writeln('  ok: $what');
}

Peer _peer(String id) => Peer(
      deviceId: id,
      deviceName: id,
      platform: 'test',
      certFingerprint: 'ff' * 32,
      token: 'tok',
      pairedAtMs: 1,
    );

Future<void> main(List<String> args) async {
  final libPath = args.isNotEmpty
      ? args[0]
      : '../native/target/debug/libllcore.so';
  final lib = DynamicLibrary.open(libPath);
  _storeOpen = lib.lookupFunction<_OpenC, _OpenD>('llcore_store_open');
  _syncCreate = lib.lookupFunction<_CreateC, _CreateD>('llcore_sync_create');
  _storeCall = lib.lookupFunction<_CallC, _CallD>('llcore_store_call');
  _syncCall = lib.lookupFunction<_CallC, _CallD>('llcore_sync_call');
  _storeClose = lib.lookupFunction<_CloseC, _CloseD>('llcore_store_close');
  _syncClose = lib.lookupFunction<_CloseC, _CloseD>('llcore_sync_close');

  const rustId = 'rust-device';
  const dartId = 'dart-device';

  // ---- Rust 侧 store+sync ----
  final mem = utf8.encode(':memory:');
  final memPtr = _bytes(mem);
  final storeOut = calloc<Pointer<Void>>();
  check(_storeOpen(memPtr, mem.length, storeOut) == 0, 'rust store open');
  final rustStore = storeOut.value;
  _call(_storeCall, rustStore, {
    'method': 'upsertPeer',
    'peer': {
      'deviceId': dartId,
      'deviceName': 'Dart',
      'platform': 'test',
      'certFingerprint': 'ff' * 32,
      'token': 'tok',
      'pairedAtMs': 1,
    },
  });
  final rustIdBytes = utf8.encode(rustId);
  final rustIdPtr = _bytes(rustIdBytes);
  final syncOut = calloc<Pointer<Void>>();
  check(
      _syncCreate(rustStore, rustIdPtr, rustIdBytes.length, syncOut) == 0,
      'rust sync create');
  final rustSync = syncOut.value;
  _call(_syncCall, rustSync, {'method': 'linkUp', 'peerId': dartId});

  // ---- Dart 侧引擎 ----
  final dir = Directory.systemTemp.createTempSync('ll_interop_');
  final identity = await Identity.loadOrCreate(dir.path);
  // Dart 引擎的本机 ID 是随机生成的;Rust 侧 peer 表按 dartId 登记,
  // 入向应用以 peerId 参数为准,不依赖 Dart 身份 ID。
  final dartStore = Store()..open('${dir.path}/chat.db');
  dartStore.selfDeviceId = dartId;
  final dartSync = SyncEngine(identity: identity, store: dartStore);
  dartStore.upsertPeer(_peer(rustId));
  final incoming = StreamController<pb.Envelope>();
  final dartOutgoing = <pb.Envelope>[];
  final sink = dartSync.attachExternalTransport(rustId, incoming.stream);
  sink.stream.listen(dartOutgoing.add);
  await Future<void>.delayed(const Duration(milliseconds: 50));
  dartOutgoing.clear();

  Future<void> pump() =>
      Future<void>.delayed(const Duration(milliseconds: 50));

  // 1) Rust → Dart
  stdout.writeln('Rust -> Dart');
  final sent = _call(_syncCall, rustSync, {
    'method': 'sendText',
    'peerId': dartId,
    'text': 'from rust',
    'msgId': 'interop-1',
    'createdAtMs': 1700000000000,
  });
  final out1 = (sent['outgoing'] as List).cast<Map<String, dynamic>>();
  check(out1.length == 1, 'rust outgoing 1 envelope');
  final envBytes = base64Decode(out1.single['envelopeBase64'] as String);
  incoming.add(pb.Envelope.fromBuffer(envBytes));
  await pump();
  final atDart = dartStore.getMessage('interop-1');
  check(atDart != null && atDart.text == 'from rust', 'dart applied rust msg');
  check(dartStore.getPeer(rustId)!.myAppliedSeq == 1, 'dart cursor=1');
  // Dart ACK → Rust
  final ack = dartOutgoing
      .where((e) => e.whichPayload() == pb.Envelope_Payload.syncAck)
      .toList();
  check(ack.length == 1, 'dart ack emitted');
  final ackOutcome = _call(_syncCall, rustSync, {
    'method': 'handleIncoming',
    'peerId': dartId,
    'envelopeBase64': base64Encode(ack.single.writeToBuffer()),
  });
  check(
      (ackOutcome['events'] as List)
          .any((e) => (e as Map)['type'] == 'messageStateChanged'),
      'rust delivered event');
  final rustMsg = _call(_storeCall, rustStore,
      {'method': 'getMessage', 'msgId': 'interop-1'});
  check(rustMsg['sendState'] == Message.sendOk, 'rust msg sendState=ok');
  final ops = _call(_storeCall, rustStore,
      {'method': 'opsSince', 'peerId': dartId, 'seq': 0});
  check((ops['value'] as List).isEmpty, 'rust ops compacted');

  // 2) Dart → Rust
  stdout.writeln('Dart -> Rust');
  dartOutgoing.clear();
  final dartMsg = await dartSync.sendText(rustId, 'from dart');
  await pump();
  final chatEnvs = dartOutgoing
      .where((e) => e.whichPayload() == pb.Envelope_Payload.chat)
      .toList();
  check(chatEnvs.length == 1, 'dart outgoing 1 chat');
  final rustOutcome = _call(_syncCall, rustSync, {
    'method': 'handleIncoming',
    'peerId': dartId,
    'envelopeBase64': base64Encode(chatEnvs.single.writeToBuffer()),
  });
  check(
      (rustOutcome['events'] as List)
          .any((e) => (e as Map)['type'] == 'messageAdded'),
      'rust messageAdded event');
  final atRust = _call(
      _storeCall, rustStore, {'method': 'getMessage', 'msgId': dartMsg.msgId});
  check(atRust['text'] == 'from dart', 'rust applied dart msg');
  final rustPeer = _call(
      _storeCall, rustStore, {'method': 'getPeer', 'deviceId': dartId});
  check(rustPeer['myAppliedSeq'] == 1, 'rust cursor=1');

  // 3) 离线补发:Rust 离线发一条,Dart Hello(cursor=1)触发重放。
  stdout.writeln('offline replay via Hello');
  _call(_syncCall, rustSync, {'method': 'linkDown', 'peerId': dartId});
  _call(_syncCall, rustSync, {
    'method': 'sendText',
    'peerId': dartId,
    'text': 'offline rust',
    'msgId': 'interop-2',
    'createdAtMs': 1700000001000,
  });
  final hello = pb.Envelope(
    id: 'hello-interop',
    hello: pb.Hello(appliedPeerSeq: Int64(dartStore.getPeer(rustId)!.myAppliedSeq)),
  );
  final replay = _call(_syncCall, rustSync, {
    'method': 'handleIncoming',
    'peerId': dartId,
    'envelopeBase64': base64Encode(hello.writeToBuffer()),
  });
  final replayOut = (replay['outgoing'] as List).cast<Map<String, dynamic>>();
  check(replayOut.length == 1, 'rust replay 1 op');
  incoming.add(pb.Envelope.fromBuffer(
      base64Decode(replayOut.single['envelopeBase64'] as String)));
  await pump();
  check(dartStore.getMessage('interop-2')?.text == 'offline rust',
      'dart applied replayed msg');
  check(dartStore.getPeer(rustId)!.myAppliedSeq == 2, 'dart cursor=2');

  await dartSync.dispose();
  await incoming.close();
  dartStore.dispose();
  _syncClose(rustSync);
  _storeClose(rustStore);
  calloc.free(memPtr);
  calloc.free(rustIdPtr);
  calloc.free(storeOut);
  calloc.free(syncOut);
  dir.deleteSync(recursive: true);
  stdout.writeln('sync interop: all passed');
  exit(0);
}
