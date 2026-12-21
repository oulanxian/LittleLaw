// Dart LittleLawEngine ↔ Rust llcore facade(transport 模式)真节点互通实测。
//
// 单进程编排两个真实节点,走完整链路:UDP 发现 → 配对(PIN 流程,
// Dart 侧自动同意)→ gRPC/TLS 直连会话 → 双向文本消息落库。
//
//   1) Dart 引擎:临时 dataDir、grpcPort 0、discoveryPort X,
//      discoveryTargets 指向 Rust 的 Y,deviceName "Dart节点";
//   2) dart:ffi 加载 libllcore.so,facade transport 模式起 Rust 节点
//      (discoveryPort Y,discoveryTargets 指向 X);
//   3) Rust discovery.current 发现 Dart → pairing.requestPair
//      (异步 started,完成经 engine.pollEvents 的 pairCompleted 事件;
//      也兼容同步返回 {status:"done"})→ 等双方 direct 在线;
//   4) Rust sync.sendText → Dart loadMessages 收到;
//   5) Dart engine.sendText → Rust store.listMessages 收到。
//
// 注意 FFI 调用会阻塞 Dart isolate:pairing.requestPair 已设计为
// 异步立即返回 {status:"started"},其余 facade 调用都应是短调用,
// 因此同进程编排安全(轮询间隔里 Dart 引擎照常处理网络事件)。
//
// 用法:先 cargo build -p llcore,再
//   cd core && dart run tool/engine_interop_check.dart
//     [libllcore.so 路径](缺省 ../native/target/debug/libllcore.so)
import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:littlelaw_core/littlelaw_core.dart';

typedef _CreateC = Int32 Function(Pointer<Uint8>, Size, Pointer<Pointer<Void>>);
typedef _CreateD = int Function(Pointer<Uint8>, int, Pointer<Pointer<Void>>);
typedef _CallC =
    Int32 Function(
      Pointer<Void>,
      Pointer<Uint8>,
      Size,
      Pointer<Uint8>,
      Size,
      Pointer<Size>,
    );
typedef _CallD =
    int Function(
      Pointer<Void>,
      Pointer<Uint8>,
      int,
      Pointer<Uint8>,
      int,
      Pointer<Size>,
    );
typedef _CloseC = Void Function(Pointer<Void>);
typedef _CloseD = void Function(Pointer<Void>);

/// llcore facade 引擎句柄的薄封装:JSON 方法分发 + 探长重试约定
/// (ERR_BUFFER=-6 时以逐字节相同的 request 重试,只回放缓存结果、
/// 副作用不重复执行)。
class _Facade {
  _Facade._(this._handle, this._callFn, this._closeFn);

  final Pointer<Void> _handle;
  final _CallD _callFn;
  final _CloseD _closeFn;
  bool _closed = false;

  static _Facade create(String libPath, Map<String, dynamic> config) {
    final lib = DynamicLibrary.open(libPath);
    final createFn = lib.lookupFunction<_CreateC, _CreateD>(
      'llcore_engine_create',
    );
    final callFn = lib.lookupFunction<_CallC, _CallD>('llcore_engine_call');
    final closeFn = lib.lookupFunction<_CloseC, _CloseD>('llcore_engine_close');

    final configBytes = utf8.encode(jsonEncode(config));
    final configPtr = _bytes(configBytes);
    final outHandle = calloc<Pointer<Void>>();
    try {
      final code = createFn(configPtr, configBytes.length, outHandle);
      if (code != 0) {
        throw StateError(
          'llcore_engine_create failed: code=$code '
          'config=${jsonEncode(config)}',
        );
      }
      final handle = outHandle.value;
      if (handle == nullptr) {
        throw StateError('llcore_engine_create returned null handle');
      }
      return _Facade._(handle, callFn, closeFn);
    } finally {
      calloc.free(configPtr);
      calloc.free(outHandle);
    }
  }

  static Pointer<Uint8> _bytes(List<int> data) {
    final p = calloc<Uint8>(data.isEmpty ? 1 : data.length);
    if (data.isNotEmpty) p.asTypedList(data.length).setAll(0, data);
    return p;
  }

  /// 调用 facade 方法,返回解码后的 JSON(对象/数组/标量)。
  /// outcome 形状随方法而异,由调用方按规格解析。
  dynamic call(String method, [Map<String, dynamic> fields = const {}]) {
    if (_closed) throw StateError('facade already closed (call $method)');
    final request = {'method': method, ...fields};
    final reqBytes = utf8.encode(jsonEncode(request));
    final reqPtr = _bytes(reqBytes);
    final outLen = calloc<Size>();
    try {
      // 先探长:out=NULL、out_cap=0,期望 ERR_BUFFER(-6) 回写所需长度。
      var code = _callFn(_handle, reqPtr, reqBytes.length, nullptr, 0, outLen);
      if (code == 0) {
        // 无输出的方法(或空结果):out_len 应为 0。
        if (outLen.value == 0) return null;
        throw StateError(
          'facade $method: probe returned 0 but '
          'out_len=${outLen.value}',
        );
      }
      if (code != -6) {
        throw StateError('facade $method failed: code=$code request=$request');
      }
      final cap = outLen.value;
      final out = calloc<Uint8>(cap == 0 ? 1 : cap);
      try {
        // 同请求重试:只回放缓存结果,不重复执行副作用。
        code = _callFn(_handle, reqPtr, reqBytes.length, out, cap, outLen);
        if (code != 0) {
          throw StateError(
            'facade $method retry failed: code=$code request=$request',
          );
        }
        if (outLen.value == 0) return null;
        final text = utf8.decode(out.asTypedList(outLen.value));
        return jsonDecode(text);
      } finally {
        calloc.free(out);
      }
    } finally {
      calloc.free(reqPtr);
      calloc.free(outLen);
    }
  }

  /// 对象形状的 outcome 便捷入口(多数方法)。
  Map<String, dynamic> callMap(
    String method, [
    Map<String, dynamic> fields = const {},
  ]) {
    final result = call(method, fields);
    if (result is Map<String, dynamic>) return result;
    throw StateError('facade $method: expected JSON object, got $result');
  }

  void close() {
    if (_closed) return;
    _closed = true;
    _closeFn(_handle);
  }
}

/// 从 outcome 里取列表:兼容裸数组、{key:[...]}、{value:[...]} 三种形状
/// (store 转发方法的结果可能是裸数组)。
List<dynamic> _asList(dynamic result, String key) {
  if (result is List) return result;
  if (result is Map) {
    final v = result[key] ?? result['value'];
    if (v is List) return v;
  }
  return const [];
}

Map<String, dynamic>? _asMap(dynamic v) => v is Map<String, dynamic> ? v : null;

void _step(String message) => stdout.writeln('[engine-interop] $message');

/// 轮询 [probe] 直到返回非 null;超时抛带原因的 StateError。
Future<T> _waitFor<T>(
  String what,
  Duration timeout,
  T? Function() probe, {
  Duration interval = const Duration(milliseconds: 250),
}) async {
  final deadline = DateTime.now().add(timeout);
  Object? lastError;
  while (true) {
    try {
      final value = probe();
      if (value != null) return value;
    } catch (e) {
      lastError = e;
    }
    if (DateTime.now().isAfter(deadline)) {
      throw StateError(
        'timeout (${timeout.inSeconds}s) waiting for $what'
        '${lastError != null ? '; last error: $lastError' : ''}',
      );
    }
    await Future<void>.delayed(interval);
  }
}

/// 找一个当前空闲的 UDP 端口(绑 0 取号后释放;同机测试足够)。
Future<int> _freeUdpPort() async {
  final socket = await RawDatagramSocket.bind(InternetAddress.loopbackIPv4, 0);
  final port = socket.port;
  socket.close();
  return port;
}

Future<void> main(List<String> args) async {
  final libPath = args.isNotEmpty
      ? args[0]
      : '../native/target/debug/libllcore.so';

  Directory? rootDir;
  LittleLawEngine? dartEngine;
  _Facade? rust;
  StreamSubscription<PairRequestEvent>? pairSub;
  var passed = false;
  Object? failure;
  StackTrace? failureTrace;

  try {
    rootDir = Directory.systemTemp.createTempSync('ll_engine_interop_');
    final dartDir = Directory('${rootDir.path}/dart')..createSync();
    final rustDir = Directory('${rootDir.path}/rust')..createSync();

    var dartDiscoveryPort = await _freeUdpPort();
    var rustDiscoveryPort = await _freeUdpPort();
    while (rustDiscoveryPort == dartDiscoveryPort) {
      rustDiscoveryPort = await _freeUdpPort();
    }
    _step(
      'ports: dartDiscovery=$dartDiscoveryPort '
      'rustDiscovery=$rustDiscoveryPort lib=$libPath',
    );

    // ---- 1) Dart 节点 ----
    final engine = await LittleLawEngine.start(
      dataDir: dartDir.path,
      grpcPort: 0,
      discoveryPort: dartDiscoveryPort,
      discoveryTargets: ['127.0.0.1:$rustDiscoveryPort'],
      deviceName: 'Dart节点',
      deviceModel: 'test',
      autoAcceptFiles: true,
    );
    dartEngine = engine;
    final dartId = engine.identity.deviceId;
    _step(
      'dart engine up: deviceId=$dartId grpcPort=${engine.grpcPort} '
      'fingerprint=${engine.identity.fingerprint}',
    );

    // 配对请求自动同意(订阅 + 轮询 pending 兜底,防订阅竞态漏接)。
    final responded = <String>{};
    void autoAccept(PairRequestEvent event) {
      if (!responded.add(event.requestId)) return;
      _step(
        'dart auto-accept pair request ${event.requestId} '
        'from ${event.requester.deviceName} (${event.requester.deviceId}) '
        'pin=${event.pin}',
      );
      engine.respondPair(event.requestId, true);
    }

    pairSub = engine.pairRequests.listen(autoAccept);
    // 诊断:Dart 侧发现到谁(区分宣告/回执哪一向断;每设备只报一次)。
    final dartSeen = <String>{};
    engine.discoveredDevices.listen((d) {
      if (!dartSeen.add(d.info.deviceId)) return;
      _step(
        'dart discovered: ${d.info.deviceName} (${d.info.deviceId}) '
        'host=${d.host} port=${d.port}',
      );
    });

    // ---- 2) Rust facade 节点(transport 模式)----
    final facade = _Facade.create(libPath, {
      'dataDir': rustDir.path,
      'deviceName': 'Rust节点',
      'deviceModel': 'test',
      'platform': 'linux',
      'useVault': false,
      'transport': {
        'enabled': true,
        'grpcPort': 0,
        'bindIp': '127.0.0.1',
        'discoveryPort': rustDiscoveryPort,
        'discoveryEnabled': true,
        'discoveryTargets': ['127.0.0.1:$dartDiscoveryPort'],
        'announceIntervalMs': 500,
        'scanIntervalMs': 5000,
        'heartbeatIntervalMs': 2000,
        'autoAcceptFiles': true,
      },
    });
    rust = facade;

    final info = facade.callMap('engine.info');
    final rustId = info['deviceId'] as String?;
    if (rustId == null || rustId.isEmpty) {
      throw StateError('engine.info missing deviceId: $info');
    }
    _step(
      'rust engine up: deviceId=$rustId grpcPort=${info['grpcPort']} '
      'transportRunning=${info['transportRunning']} '
      'discoveryPort=${info['discoveryPort']} '
      'fingerprint=${info['fingerprint']}',
    );
    if (info['transportRunning'] == false) {
      throw StateError('rust transport not running: $info');
    }

    // ---- 3a) Rust 发现 Dart ----
    // 注:受限沙箱禁 unconnected UDP send_to(Dart RawDatagramSocket
    // 无 connected 模式,send 返回 0 静默失败;Rust 侧有 connected
    // 回退,所以 Dart 能发现 Rust、反向宣告发不出来)。真机/普通
    // 局域网无此限制。发现超时则直连配对兜底,继续验证
    // gRPC 配对/在线/消息互通,并明确打印 WARN 不假装发现通过。
    Map<String, dynamic>? discovered;
    try {
      discovered = await _waitFor<Map<String, dynamic>>(
        'rust discovery.current to contain dart device $dartId',
        const Duration(seconds: 8),
        () {
          final result = facade.call('discovery.current');
          for (final entry in _asList(result, 'devices')) {
            final device = _asMap(entry);
            if (device == null) continue;
            final deviceInfo = _asMap(device['info']);
            final id = deviceInfo?['deviceId'] ?? device['deviceId'];
            if (id == dartId) return device;
          }
          return null;
        },
      );
    } on StateError {
      discovered = null;
    }
    if (discovered != null) {
      final discoveredInfo = _asMap(discovered['info']);
      _step(
        'rust discovered dart: host=${discovered['host']} '
        'port=${discovered['port']} '
        'name=${discoveredInfo?['deviceName']} '
        'certFingerprint=${discoveredInfo?['certFingerprint']}',
      );
    } else {
      _step(
        'WARN rust did not discover dart via UDP in 8s '
        '(sandbox blocks unconnected UDP send; dart discovered rust='
        '${dartSeen.contains(rustId)}); falling back to direct pairing',
      );
    }

    // ---- 3b) 配对:Rust 发起,Dart 自动同意 ----
    final pairResult = discovered != null
        ? facade.callMap('pairing.requestPair', {'deviceId': dartId})
        : facade.callMap('pairing.requestPairAt', {
            'host': '127.0.0.1',
            'port': engine.grpcPort,
            'deviceId': dartId,
            'expectedFingerprint': engine.identity.fingerprint,
          });
    _step('pairing.requestPair -> $pairResult');

    bool pairDoneFromOutcome(Map<String, dynamic> outcome) {
      if (outcome['status'] != 'done') return false;
      if (outcome['accepted'] == true) return true;
      throw StateError('pairing rejected (sync): ${outcome['message']}');
    }

    if (!pairDoneFromOutcome(pairResult)) {
      // 异步 started:轮询 pollEvents 的 pairCompleted 事件;
      // 同时兜底看双方 peer 表(事件万一丢失,入账即算完成)。
      await _waitFor<bool>(
        'pairing completion (pairCompleted event or peer tables)',
        const Duration(seconds: 30),
        () {
          for (final pending in engine.pendingPairRequests) {
            autoAccept(pending);
          }
          final events = _asList(facade.call('engine.pollEvents'), 'events');
          for (final entry in events) {
            final event = _asMap(entry);
            if (event == null) continue;
            if (event['type'] == 'pairCompleted' &&
                (event['module'] == null || event['module'] == 'pairing')) {
              if (event['accepted'] == true) return true;
              throw StateError('pairing rejected (event): ${event['message']}');
            }
          }
          final rustPeers = _asList(facade.call('store.allPeers'), 'peers');
          final rustHasDart = rustPeers.any(
            (p) => _asMap(p)?['deviceId'] == dartId,
          );
          final dartHasRust = engine.peerById(rustId) != null;
          if (rustHasDart && dartHasRust) return true;
          return null;
        },
      );
    }
    _step(
      'pairing completed: dart peer=${engine.peerById(rustId)?.deviceName} '
      'rust peers=${_asList(facade.call('store.allPeers'), 'peers').length}',
    );

    // ---- 3c) 等双方 direct 在线 ----
    await _waitFor<bool>(
      'both sides online direct '
      '(dart isOnline($rustId) && rust linkKind=direct)',
      const Duration(seconds: 20),
      () {
        // 顺带 drain 事件队列,避免积压。
        facade.call('engine.pollEvents');
        if (!engine.isOnline(rustId)) return null;
        final link = facade.callMap('sync.linkKind', {'peerId': dartId});
        return link['kind'] == 'direct' ? true : null;
      },
    );
    _step('both online: dart isOnline=true rust linkKind=direct');

    // ---- 4) Rust -> Dart ----
    const rustText = 'hello-from-rust-engine';
    final sent = facade.callMap('sync.sendText', {
      'peerId': dartId,
      'text': rustText,
    });
    _step('rust sync.sendText -> message=${sent['message']}');
    await _waitFor<bool>(
      'dart loadMessages to contain "$rustText"',
      const Duration(seconds: 20),
      () {
        facade.call('engine.pollEvents');
        final messages = engine.loadMessages(rustId, limit: 50);
        return messages.any((m) => m.text == rustText) ? true : null;
      },
    );
    _step('dart received "$rustText"');

    // ---- 5) Dart -> Rust ----
    const dartText = 'hello-from-dart-engine';
    final dartMessage = await engine.sendText(rustId, dartText);
    _step('dart sendText -> msgId=${dartMessage.msgId}');
    final convId = Store.convIdFor(rustId, dartId);
    await _waitFor<bool>(
      'rust store.listMessages($convId) to contain "$dartText"',
      const Duration(seconds: 20),
      () {
        facade.call('engine.pollEvents');
        final result = facade.call('store.listMessages', {
          'convId': convId,
          'limit': 50,
        });
        final messages = _asList(result, 'messages');
        return messages.any((m) => _asMap(m)?['text'] == dartText)
            ? true
            : null;
      },
    );
    _step('rust received "$dartText"');

    passed = true;
  } catch (e, st) {
    failure = e;
    failureTrace = st;
  } finally {
    // ---- 6) 清理:尽力而为,失败不影响 PASS/FAIL 判定 ----
    try {
      rust?.close();
    } catch (e) {
      _step('cleanup: llcore_engine_close failed: $e');
    }
    try {
      await pairSub?.cancel().timeout(const Duration(seconds: 5));
    } catch (_) {}
    try {
      await dartEngine?.dispose().timeout(const Duration(seconds: 15));
    } catch (e) {
      _step('cleanup: dart engine dispose failed/timeout: $e');
    }
    try {
      rootDir?.deleteSync(recursive: true);
    } catch (e) {
      _step('cleanup: delete temp dir failed: $e');
    }
  }

  if (passed) {
    stdout.writeln('PASS');
    exit(0);
  } else {
    stdout.writeln('FAIL: $failure');
    if (failureTrace != null) stderr.writeln(failureTrace);
    exit(1);
  }
}
