// Store 样本库生成器(阶段 3:Rust store 迁移的旧库直读金标)。
//
// 用现版 Dart Store 建库并填充确定性数据,产出
// native/llcore/tests/golden/store_sample.db;Rust 侧测试把样本复制到
// 临时目录后打开(打开会执行迁移/GC,不能直接开入库原件),断言
// peers/messages/groups/ops/unpair_outbox/meta 数据一致且迁移幂等。
//
// 用法:cd core && dart run tool/gen_store_sample.dart [输出路径]
// (sqlite3 3.x 走 native assets hook,直跑 VM 绕 hook 会找不到
//  libsqlite3.so,必须 dart run 让 hook 构建。)
// 缺省输出 ../native/llcore/tests/golden/store_sample.db。
// 全部为固定测试数据,禁止换成真实用户数据。
import 'dart:io';
import 'dart:typed_data';

import 'package:sqlite3/sqlite3.dart';

import 'package:littlelaw_core/src/store/store.dart';

void main(List<String> args) {
  final out = args.isNotEmpty
      ? args[0]
      : '../native/llcore/tests/golden/store_sample.db';
  for (final suffix in ['', '-wal', '-shm']) {
    final f = File('$out$suffix');
    if (f.existsSync()) f.deleteSync();
  }
  File(out).parent.createSync(recursive: true);

  const selfId = 'dev-self';
  const peerA = 'dev-aaa';
  const peerB = 'dev-bbb';
  final convAB = Store.convIdFor(selfId, peerA); // dev-aaa:dev-self

  final store = Store()..open(out);
  store.selfDeviceId = selfId;

  final a = Peer(
    deviceId: peerA,
    deviceName: 'Alice 手机',
    platform: 'android',
    certFingerprint: 'aa' * 32,
    token: 'token-a',
    deviceModel: 'Xiaomi 13',
    lastHost: '192.168.1.10',
    lastPort: 50051,
    pairedAtMs: 1700000001000,
    lastSeenMs: 1700000002000,
    myAppliedSeq: 3,
    peerAppliedSeq: 2,
    certDerBase64: 'Q0VSVA==',
  );
  final b = Peer(
    deviceId: peerB,
    deviceName: '我的电脑',
    platform: 'windows',
    certFingerprint: 'bb' * 32,
    token: 'token-b',
    isSelfDevice: true,
    pairedAtMs: 1700000003000,
  );
  // 先排一条 A 的解绑通知,再 upsert A:应被副作用清掉。
  store.queueUnpairNotice(a);
  store.upsertPeer(a);
  store.upsertPeer(b);
  store.setPeerEpoch(peerA, 424242);
  // 幽灵对端的解绑出箱保留在样本里。
  store.queueUnpairNotice(
    Peer(
      deviceId: 'dev-ghost',
      deviceName: '',
      platform: '',
      certFingerprint: 'cc' * 32,
      token: 'token-ghost',
      pairedAtMs: 1700000004000,
      lastHost: '192.168.1.99',
      lastPort: 50052,
    ),
  );

  store.ensureConversation(convAB, peerA);
  store.insertGroup(
    Group(
      id: 'grp1',
      name: '家庭群',
      createdAtMs: 1700000005000,
      memberIds: [selfId, peerA, peerB],
    ),
  );

  Message msg({
    required String id,
    required String conv,
    required String sender,
    required int lamport,
    required int at,
    int kind = Message.kindText,
    String text = '',
    String? fileId,
    String? fileName,
    int? fileSize,
    String? fileSha256,
    String? filePath,
    int fileState = 0,
    int durationMs = 0,
    bool read = false,
    Map<String, String>? reactions,
    int sendState = 0,
    String entities = '',
    int expireAfterSec = 0,
    String albumId = '',
    bool spoiler = false,
    bool edited = false,
  }) => Message(
    msgId: id,
    convId: conv,
    senderId: sender,
    lamport: lamport,
    createdAtMs: at,
    kind: kind,
    text: text,
    fileId: fileId,
    fileName: fileName,
    fileSize: fileSize,
    fileSha256: fileSha256,
    filePath: filePath,
    fileState: fileState,
    durationMs: durationMs,
    read: read,
    reactions: reactions,
    sendState: sendState,
    entities: entities,
    expireAfterSec: expireAfterSec,
    albumId: albumId,
    spoiler: spoiler,
    edited: edited,
  );

  store.insertMessage(
    msg(
      id: 'm1',
      conv: convAB,
      sender: peerA,
      lamport: 1,
      at: 1700000010000,
      text: '你好,这是第一条',
      reactions: {selfId: '👍'},
    ),
  );
  store.insertMessage(
    msg(
      id: 'm2',
      conv: convAB,
      sender: selfId,
      lamport: 2,
      at: 1700000020000,
      text: r'100%_done \ path',
      read: true,
      entities: '[{"type":"bold","offset":0,"length":3}]',
    ),
  );
  store.insertMessage(
    msg(
      id: 'm3',
      conv: convAB,
      sender: peerA,
      lamport: 3,
      at: 1700000030000,
      kind: Message.kindImage,
      fileId: 'file-1',
      fileName: 'photo_100%.jpg',
      fileSize: 123456,
      fileSha256: 'dd' * 32,
      filePath: '/data/files/photo.jpg',
      fileState: Message.fileStateDone,
      albumId: 'album-1',
      spoiler: true,
    ),
  );
  store.insertMessage(
    msg(
      id: 'm4',
      conv: convAB,
      sender: selfId,
      lamport: 4,
      at: 1700000040000,
      kind: Message.kindVoice,
      fileId: 'file-2',
      fileName: 'voice.m4a',
      fileSize: 4321,
      fileState: Message.fileStateDone,
      durationMs: 3200,
      sendState: Message.sendQueued,
      expireAfterSec: 60,
      edited: true,
    ),
  );
  store.insertMessage(
    msg(
      id: 'm5',
      conv: Group.convIdOf('grp1'),
      sender: peerB,
      lamport: 1,
      at: 1700000050000,
      text: '群里一条',
    ),
  );
  store.insertMessage(
    msg(
      id: 'm6',
      conv: convAB,
      sender: selfId,
      lamport: 5,
      at: 1700000060000,
      kind: Message.kindSystem,
      text: '已与 dev-aaa 解除配对',
    ),
  );
  // 删除墓碑:m-del 插入后删除,样本里只剩墓碑。
  store.insertMessage(
    msg(
      id: 'm-del',
      conv: convAB,
      sender: peerA,
      lamport: 6,
      at: 1700000070000,
      text: '将被删除',
    ),
  );
  store.deleteMessages(convAB, ['m-del']);

  // Lamport 水位:observe 20 后 next 应为 21(水位落 22)。
  store.observeLamport(convAB, 20);
  final allocated = store.nextLamport(convAB);
  if (allocated != 21) {
    throw StateError('nextLamport expected 21, got $allocated');
  }

  // ops:A 三条(msg/delete/clear),B 一条。delete 将被做旧(过期 noop)。
  final seqs = <int>[
    store.appendOp(peerA, Op.typeMsg, Uint8List.fromList([1, 2, 3])),
    store.appendOp(peerA, Op.typeDelete, Uint8List.fromList([9])),
    store.appendOp(peerB, Op.typeMsg, Uint8List.fromList([4, 5])),
    store.appendOp(peerA, Op.typeClear, Uint8List.fromList([7, 7])),
  ];
  if (seqs.toString() != '[1, 2, 1, 3]') {
    throw StateError('appendOp seqs unexpected: $seqs');
  }

  final epoch = store.localEpoch;
  store.checkpoint();
  store.dispose();

  // 原始 SQL 做旧/固定时间戳,保证样本可复现:
  // - A 的 delete op created_ms 置为 49 小时前(opsSince 应 noop 占位);
  // - 其余 op / unpair / 墓碑时间固定;
  // - 插入一条远古墓碑,Rust 打开时应被 48h GC 清掉。
  final now = DateTime.now().millisecondsSinceEpoch;
  final db = sqlite3.open(out);
  db.execute('PRAGMA journal_mode=WAL;');
  db.execute(
    'UPDATE ops SET created_ms=? WHERE peer_id=? AND pseq=2',
    [now - 49 * 3600 * 1000, peerA],
  );
  db.execute(
    'UPDATE ops SET created_ms=? WHERE NOT (peer_id=? AND pseq=2)',
    [now, peerA],
  );
  db.execute(
    'UPDATE unpair_outbox SET created_ms=1700000004000 WHERE device_id=?',
    ['dev-ghost'],
  );
  db.execute(
    'UPDATE deleted_msgs SET at_ms=? WHERE msg_id=?',
    [now, 'm-del'],
  );
  db.execute(
    'INSERT OR REPLACE INTO deleted_msgs (msg_id, at_ms) VALUES (?,?)',
    ['m-ancient', 1],
  );
  db.execute('PRAGMA wal_checkpoint(TRUNCATE);');
  db.close();

  stdout.writeln('store sample written: $out (localEpoch=$epoch)');
}
