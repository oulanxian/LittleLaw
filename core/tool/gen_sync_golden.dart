// 同步金标向量生成器(阶段 4:Rust 内核迁移的同步协议兼容面冻结)。
//
// 用现有 Dart protobuf / Store / SyncEngine 生成
// native/llcore/tests/golden/sync_vectors.json:
// - envelopes: 各 payload 类型的 Envelope 线上字节(hex)+ 关键字段;
// - opPayloads: ops 表落库 payload 的存储形态(源端 op_seq=0,重放时
// 由 _replayOps 按分配 seq 回填;noop 为过期墓碑合成占位,空 payload);
// - scenarios: 用真实 Store/SyncEngine 跑出的游标/纪元/lamport/墓碑/
// 过期删除等行为期望(数值/布尔/消息存在性)。
//
// 每个向量生成后立即回读自验:信封与 op payload 解码后重编码须逐字节
// 一致;场景期望先与手工推导的常量断言相等才写入——行为变了生成器
// 直接抛错,不会静默把新行为冻结成金标。
//
// 用法:cd core && dart run tool/gen_sync_golden.dart [输出路径]
// 缺省输出 ../native/llcore/tests/golden/sync_vectors.json。
// (sqlite3 3.x 走 native assets hook,直跑 VM 带 --packages
// 会找不到 libsqlite3.so,必须 dart run 让 hook 构建,
// 同 gen_store_sample。)
//
// 确定性:全部 ID/时间戳/epoch 为固定种子;场景里引擎随机生成的
// 信封 UUID、本机 epoch、消息 UUID/创建时间一律不记录,只记录
// 游标/计数/存在性等确定性结果。重跑输出逐字节稳定。
//
// 注意两个易漏的现版细节(已如实冻结,勿"修正"):
// - ReadReceipt/ReactionUpdate 转发给自设备时,落库 payload 保留
// 来源 op_seq(不归零),靠重放回填覆盖;
// - 入向消息镜像转发构造的 ChatMessage 只带子集字段(无 entities/
// expire/album/spoiler/edited/read),与出向镜像(_chatToProto
// 全字段)不同。
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:fixnum/fixnum.dart';
import 'package:sqlite3/sqlite3.dart' as sqlite;

import 'package:littlelaw_core/src/generated/littlelaw.pb.dart' as pb;
import 'package:littlelaw_core/src/identity/identity.dart';
import 'package:littlelaw_core/src/store/store.dart';
import 'package:littlelaw_core/src/sync/sync_engine.dart';

// ------------------------------------------------------------ 固定种子

const meId = 'device-me';
const friendId = 'device-friend';
const selfId = 'device-self';
const groupId = 'group-1';
const ts = 1735689600000; // 2025-01-01T00:00:00Z
const shaHex =
    '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';
const entitiesJson = '[{"t":"bold","o":0,"l":2}]';

final avatarBytes = <int>[
  0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG magic
  ...utf8.encode('golden-avatar'),
];
final groupAvatarBytes = <int>[
  0x89,
  0x50,
  0x4E,
  0x47,
  0x0D,
  0x0A,
  0x1A,
  0x0A,
  ...utf8.encode('golden-group-avatar'),
];

// ------------------------------------------------------------ 小工具

String hex(List<int> b) =>
    b.map((x) => x.toRadixString(16).padLeft(2, '0')).join();

Uint8List unhex(String s) => Uint8List.fromList([
  for (var i = 0; i + 1 < s.length; i += 2)
    int.parse(s.substring(i, i + 2), radix: 16),
]);

bool bytesEq(List<int> a, List<int> b) {
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) return false;
  }
  return true;
}

bool deepEq(Object? a, Object? b) {
  if (a is Map && b is Map) {
    if (a.length != b.length) return false;
    for (final k in a.keys) {
      if (!b.containsKey(k) || !deepEq(a[k], b[k])) return false;
    }
    return true;
  }
  if (a is List && b is List) {
    if (a.length != b.length) return false;
    for (var i = 0; i < a.length; i++) {
      if (!deepEq(a[i], b[i])) return false;
    }
    return true;
  }
  return a == b;
}

void check(bool ok, String what) {
  if (!ok) throw StateError('sync golden self-check failed: $what');
}

void checkEq(Object? actual, Object? expected, String what) {
  if (!deepEq(actual, expected)) {
    throw StateError(
      'sync golden self-check failed: $what\n'
      ' actual: ${jsonEncode(actual)}\n'
      ' expected: ${jsonEncode(expected)}',
    );
  }
}

// ------------------------------------------------------------ 字段提取
// 字段一律从提取,保证 fields 与 hex 字节自洽。
// 键名为 proto snake_case;int64 落 JSON 整数(种子均 < 2^53);
// bytes 落 *_hex + *_len。

Map<String, Object?> helloFields(pb.Hello h) => {
  'applied_peer_seq': h.appliedPeerSeq.toInt(),
  'epoch': h.epoch.toInt(),
};

Map<String, Object?> chatFields(pb.ChatMessage c) => {
  'msg_id': c.msgId,
  'op_seq': c.opSeq.toInt(),
  'lamport': c.lamport.toInt(),
  'created_at_ms': c.createdAtMs.toInt(),
  'kind': c.kind,
  'text': c.text,
  'file_id': c.fileId,
  'file_name': c.fileName,
  'file_size': c.fileSize.toInt(),
  'file_sha256': c.fileSha256,
  'conv_peer': c.convPeer,
  'sender': c.sender,
  'group_id': c.groupId,
  'duration_ms': c.durationMs,
  'read': c.read,
  'entities': c.entities,
  'expire_after_sec': c.expireAfterSec,
  'album_id': c.albumId,
  'spoiler': c.spoiler,
  'edited': c.edited,
};

Map<String, Object?> deletedFields(pb.ChatDeleted d) => {
  'op_seq': d.opSeq.toInt(),
  'msg_ids': d.msgIds.toList(),
  'clear_all': d.clearAll,
  'conv_peer': d.convPeer,
  'group_id': d.groupId,
};

Map<String, Object?> groupSyncFields(pb.GroupSync g) => {
  'group_id': g.groupId,
  'name': g.name,
  'member_ids': g.memberIds.toList(),
  'created_at_ms': g.createdAtMs.toInt(),
  'dissolved': g.dissolved,
  'avatar_png_hex': hex(g.avatarPng),
  'avatar_png_len': g.avatarPng.length,
  'op_seq': g.opSeq.toInt(),
};

Map<String, Object?> receiptFields(pb.ReadReceipt r) => {
  'reader': r.reader,
  'conv_peer': r.convPeer,
  'group_id': r.groupId,
  'msg_ids': r.msgIds.toList(),
  'op_seq': r.opSeq.toInt(),
};

Map<String, Object?> reactionFields(pb.ReactionUpdate r) => {
  'msg_id': r.msgId,
  'group_id': r.groupId,
  'conv_peer': r.convPeer,
  'device_id': r.deviceId,
  'emoji': r.emoji,
  'op_seq': r.opSeq.toInt(),
};

Map<String, Object?> profileFields(pb.ProfileUpdate p) => {
  'device_name': p.deviceName,
  'avatar_png_hex': hex(p.avatarPng),
  'avatar_png_len': p.avatarPng.length,
  'op_seq': p.opSeq.toInt(),
};

String payloadName(pb.Envelope env) => switch (env.whichPayload()) {
  pb.Envelope_Payload.hello => 'hello',
  pb.Envelope_Payload.chat => 'chat',
  pb.Envelope_Payload.chatDeleted => 'chat_deleted',
  pb.Envelope_Payload.clipboard => 'clipboard',
  pb.Envelope_Payload.syncAck => 'sync_ack',
  pb.Envelope_Payload.heartbeat => 'heartbeat',
  pb.Envelope_Payload.groupSync => 'group_sync',
  pb.Envelope_Payload.readReceipt => 'read_receipt',
  pb.Envelope_Payload.reaction => 'reaction',
  pb.Envelope_Payload.profileUpdate => 'profile_update',
  pb.Envelope_Payload.noop => 'noop',
  pb.Envelope_Payload.notSet => 'not_set',
  _ => env.whichPayload().name,
};

Map<String, Object?> envelopeFields(pb.Envelope env) {
  final payloadFields = switch (env.whichPayload()) {
    pb.Envelope_Payload.hello => helloFields(env.hello),
    pb.Envelope_Payload.chat => chatFields(env.chat),
    pb.Envelope_Payload.chatDeleted => deletedFields(env.chatDeleted),
    pb.Envelope_Payload.clipboard => {
      'text': env.clipboard.text,
      'at_ms': env.clipboard.atMs.toInt(),
    },
    pb.Envelope_Payload.syncAck => {
      'envelope_ids': env.syncAck.envelopeIds.toList(),
      'applied_peer_seq': env.syncAck.appliedPeerSeq.toInt(),
    },
    pb.Envelope_Payload.heartbeat => {
      'at_ms': env.heartbeat.atMs.toInt(),
      'reply': env.heartbeat.reply,
    },
    pb.Envelope_Payload.groupSync => groupSyncFields(env.groupSync),
    pb.Envelope_Payload.readReceipt => receiptFields(env.readReceipt),
    pb.Envelope_Payload.reaction => reactionFields(env.reaction),
    pb.Envelope_Payload.profileUpdate => profileFields(env.profileUpdate),
    pb.Envelope_Payload.noop => {'op_seq': env.noop.opSeq.toInt()},
    _ => <String, Object?>{},
  };
  return {'id': env.id, 'payload': payloadName(env), ...payloadFields};
}

/// 信封向量:编码 → 解码 → 重编码逐字节一致 → 字段取自解码对象。
Map<String, Object?> envelopeVector(String name, pb.Envelope env) {
  final bytes = env.writeToBuffer();
  final decoded = pb.Envelope.fromBuffer(bytes);
  check(bytesEq(decoded.writeToBuffer(), bytes), 'envelope $name re-encode');
  check(
    decoded.whichPayload() == env.whichPayload(),
    'envelope $name payload kind',
  );
  check(bytesEq(unhex(hex(bytes)), bytes), 'envelope $name hex roundtrip');
  return {'name': name, 'hex': hex(bytes), 'fields': envelopeFields(decoded)};
}

/// op payload 向量:payload 为某 proto 消息的落库字节(或 noop 空字节)。
/// [expectOpSeq] 为解码后应得的 op_seq(源端形态 0;转发回执/回应保留
/// 来源序号;noop 无字节可解,传 null)。
Map<String, Object?> opPayloadVector(
  String name,
  String type,
  List<int> payload, {
  required int? expectOpSeq,
}) {
  final Map<String, Object?> fields;
  if (type == Op.typeNoop) {
    check(payload.isEmpty, 'op payload $name noop empty');
    fields = {'payload_empty': true};
  } else {
    final (reencoded, extracted, opSeq) = switch (type) {
      Op.typeMsg => () {
        final m = pb.ChatMessage.fromBuffer(payload);
        return (m.writeToBuffer(), chatFields(m), m.opSeq.toInt());
      }(),
      Op.typeDelete || Op.typeClear => () {
        final m = pb.ChatDeleted.fromBuffer(payload);
        return (m.writeToBuffer(), deletedFields(m), m.opSeq.toInt());
      }(),
      Op.typeGroup => () {
        final m = pb.GroupSync.fromBuffer(payload);
        return (m.writeToBuffer(), groupSyncFields(m), m.opSeq.toInt());
      }(),
      Op.typeReceipt => () {
        final m = pb.ReadReceipt.fromBuffer(payload);
        return (m.writeToBuffer(), receiptFields(m), m.opSeq.toInt());
      }(),
      Op.typeReaction => () {
        final m = pb.ReactionUpdate.fromBuffer(payload);
        return (m.writeToBuffer(), reactionFields(m), m.opSeq.toInt());
      }(),
      Op.typeProfile => () {
        final m = pb.ProfileUpdate.fromBuffer(payload);
        return (m.writeToBuffer(), profileFields(m), m.opSeq.toInt());
      }(),
      _ => throw ArgumentError('unknown op type $type'),
    };
    check(bytesEq(reencoded, payload), 'op payload $name re-encode');
    checkEq(opSeq, expectOpSeq, 'op payload $name op_seq');
    fields = extracted;
  }
  return {'name': name, 'type': type, 'hex': hex(payload), 'fields': fields};
}

// ------------------------------------------------------------ 信封向量

List<Map<String, Object?>> buildEnvelopes() {
  pb.Envelope env(String id, void Function(pb.Envelope) fill) {
    final e = pb.Envelope(id: id);
    fill(e);
    return e;
  }

  return [
    envelopeVector(
      'hello_cursor_epoch',
      env(
        'env-hello-cursor-epoch',
        (e) => e.hello = pb.Hello(
          appliedPeerSeq: Int64(42),
          epoch: Int64(1234567890123),
        ),
      ),
    ),
    // 默认空 Hello:子消息存在但全默认(applied=0, epoch=0 旧端形态)。
    envelopeVector(
      'hello_default_empty',
      env('env-hello-default-empty', (e) => e.hello = pb.Hello()),
    ),
    envelopeVector('envelope_empty', pb.Envelope()),
    // 全字段 ChatMessage:冻结全部字段号/类型(组合本身非真实业务形态;
    // read=true 引擎从不写入,仅 proto 形态)。
    envelopeVector(
      'chat_full_fields',
      env(
        'env-chat-full-fields',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-full-001',
          opSeq: Int64(11),
          lamport: Int64(7),
          createdAtMs: Int64(ts),
          kind: Message.kindFile,
          text: 'caption 全字段',
          fileId: 'file-001',
          fileName: '报告.pdf',
          fileSize: Int64(1234567),
          fileSha256: shaHex,
          convPeer: friendId,
          sender: meId,
          groupId: groupId,
          durationMs: 4321,
          read: true,
          entities: entitiesJson,
          expireAfterSec: 3600,
          albumId: 'album-1',
          spoiler: true,
          edited: true,
        ),
      ),
    ),
    envelopeVector(
      'chat_text_plain',
      env(
        'env-chat-text-plain',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-text-001',
          opSeq: Int64(1),
          lamport: Int64(1),
          createdAtMs: Int64(ts),
          kind: Message.kindText,
          text: '你好 LittleLaw 👋',
          entities: entitiesJson,
        ),
      ),
    ),
    envelopeVector(
      'chat_file',
      env(
        'env-chat-file',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-file-001',
          opSeq: Int64(2),
          lamport: Int64(2),
          createdAtMs: Int64(ts + 1000),
          kind: Message.kindFile,
          text: '文件说明',
          fileId: 'file-002',
          fileName: 'data.bin',
          fileSize: Int64(987654321),
          fileSha256: shaHex,
        ),
      ),
    ),
    envelopeVector(
      'chat_voice',
      env(
        'env-chat-voice',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-voice-001',
          opSeq: Int64(3),
          lamport: Int64(3),
          createdAtMs: Int64(ts + 2000),
          kind: Message.kindVoice,
          fileId: 'file-003',
          fileName: 'voice.m4a',
          fileSize: Int64(54321),
          fileSha256: shaHex,
          durationMs: 6500,
        ),
      ),
    ),
    // 编辑更新:同 msg_id + edited=true 覆盖正文/entities。
    envelopeVector(
      'chat_edited',
      env(
        'env-chat-edited',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-text-001',
          opSeq: Int64(4),
          lamport: Int64(1),
          createdAtMs: Int64(ts),
          kind: Message.kindText,
          text: '你好 LittleLaw(已编辑)👋',
          entities: entitiesJson,
          edited: true,
        ),
      ),
    ),
    // 多设备镜像(出向 _mirrorChat 形态):conv_peer=会话对方,
    // sender=原作者(我),其余为 _chatToProto 全字段。
    envelopeVector(
      'chat_mirror_conv_peer_sender',
      env(
        'env-chat-mirror',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-mirror-001',
          opSeq: Int64(5),
          lamport: Int64(4),
          createdAtMs: Int64(ts + 3000),
          kind: Message.kindText,
          text: '镜像消息',
          convPeer: friendId,
          sender: meId,
          entities: entitiesJson,
          expireAfterSec: 60,
        ),
      ),
    ),
    envelopeVector(
      'chat_group',
      env(
        'env-chat-group',
        (e) => e.chat = pb.ChatMessage(
          msgId: 'msg-group-001',
          opSeq: Int64(6),
          lamport: Int64(5),
          createdAtMs: Int64(ts + 4000),
          kind: Message.kindText,
          text: '群消息',
          sender: friendId,
          groupId: groupId,
        ),
      ),
    ),
    envelopeVector(
      'chat_deleted_single',
      env(
        'env-chat-deleted-single',
        (e) => e.chatDeleted = pb.ChatDeleted(
          opSeq: Int64(7),
          msgIds: ['msg-text-001'],
        ),
      ),
    ),
    envelopeVector(
      'chat_deleted_clear_all',
      env(
        'env-chat-deleted-clear-all',
        (e) => e.chatDeleted = pb.ChatDeleted(
          opSeq: Int64(8),
          msgIds: ['msg-text-001', 'msg-file-001'],
          clearAll: true,
        ),
      ),
    ),
    // 镜像删除:conv_peer 指向接收方视角的会话对方。
    envelopeVector(
      'chat_deleted_mirror',
      env(
        'env-chat-deleted-mirror',
        (e) => e.chatDeleted = pb.ChatDeleted(
          opSeq: Int64(9),
          msgIds: ['msg-mirror-001'],
          convPeer: friendId,
        ),
      ),
    ),
    envelopeVector(
      'chat_deleted_group',
      env(
        'env-chat-deleted-group',
        (e) => e.chatDeleted = pb.ChatDeleted(
          opSeq: Int64(10),
          msgIds: ['msg-group-001'],
          groupId: groupId,
        ),
      ),
    ),
    envelopeVector(
      'group_sync',
      env(
        'env-group-sync',
        (e) => e.groupSync = pb.GroupSync(
          groupId: groupId,
          name: '金标群',
          memberIds: [meId, friendId, selfId],
          createdAtMs: Int64(ts),
          avatarPng: groupAvatarBytes,
          opSeq: Int64(11),
        ),
      ),
    ),
    envelopeVector(
      'group_sync_dissolved',
      env(
        'env-group-sync-dissolved',
        (e) => e.groupSync = pb.GroupSync(
          groupId: groupId,
          name: '金标群',
          memberIds: [meId, friendId, selfId],
          createdAtMs: Int64(ts),
          dissolved: true,
          opSeq: Int64(12),
        ),
      ),
    ),
    envelopeVector(
      'read_receipt',
      env(
        'env-read-receipt',
        (e) => e.readReceipt = pb.ReadReceipt(
          reader: friendId,
          convPeer: meId,
          msgIds: ['msg-text-001', 'msg-file-001'],
          opSeq: Int64(13),
        ),
      ),
    ),
    envelopeVector(
      'read_receipt_group',
      env(
        'env-read-receipt-group',
        (e) => e.readReceipt = pb.ReadReceipt(
          reader: friendId,
          groupId: groupId,
          msgIds: ['msg-group-001'],
          opSeq: Int64(14),
        ),
      ),
    ),
    envelopeVector(
      'reaction_set',
      env(
        'env-reaction-set',
        (e) => e.reaction = pb.ReactionUpdate(
          msgId: 'msg-text-001',
          convPeer: friendId,
          deviceId: friendId,
          emoji: '👍',
          opSeq: Int64(15),
        ),
      ),
    ),
    // emoji 空串 = 取消回应(proto3 默认值不落字节)。
    envelopeVector(
      'reaction_clear',
      env(
        'env-reaction-clear',
        (e) => e.reaction = pb.ReactionUpdate(
          msgId: 'msg-text-001',
          convPeer: friendId,
          deviceId: friendId,
          emoji: '',
          opSeq: Int64(16),
        ),
      ),
    ),
    envelopeVector(
      'reaction_group',
      env(
        'env-reaction-group',
        (e) => e.reaction = pb.ReactionUpdate(
          msgId: 'msg-group-001',
          groupId: groupId,
          deviceId: friendId,
          emoji: '❤️',
          opSeq: Int64(17),
        ),
      ),
    ),
    envelopeVector(
      'profile_update_avatar',
      env(
        'env-profile-update-avatar',
        (e) => e.profileUpdate = pb.ProfileUpdate(
          deviceName: '金标设备',
          avatarPng: avatarBytes,
          opSeq: Int64(18),
        ),
      ),
    ),
    envelopeVector(
      'profile_update_name_only',
      env(
        'env-profile-update-name-only',
        (e) => e.profileUpdate = pb.ProfileUpdate(
          deviceName: '金标设备',
          opSeq: Int64(19),
        ),
      ),
    ),
    envelopeVector(
      'noop',
      env('env-noop', (e) => e.noop = pb.Noop(opSeq: Int64(20))),
    ),
    envelopeVector(
      'noop_default_empty',
      env('env-noop-default-empty', (e) => e.noop = pb.Noop()),
    ),
    // 引擎实际发出的 SyncAck 形态:只有 applied_peer_seq,无 envelope_ids。
    envelopeVector(
      'sync_ack_engine_form',
      env(
        'env-sync-ack-engine-form',
        (e) => e.syncAck = pb.SyncAck(appliedPeerSeq: Int64(21)),
      ),
    ),
    envelopeVector(
      'sync_ack_with_envelope_ids',
      env(
        'env-sync-ack-with-envelope-ids',
        (e) => e.syncAck = pb.SyncAck(
          envelopeIds: ['env-chat-text-plain', 'env-chat-file'],
          appliedPeerSeq: Int64(22),
        ),
      ),
    ),
    envelopeVector(
      'clipboard_sync',
      env(
        'env-clipboard-sync',
        (e) => e.clipboard = pb.ClipboardSync(
          text: '剪贴板金标 📋',
          atMs: Int64(ts + 5000),
        ),
      ),
    ),
    envelopeVector(
      'heartbeat',
      env(
        'env-heartbeat',
        (e) => e.heartbeat = pb.Heartbeat(atMs: Int64(ts + 6000)),
      ),
    ),
    envelopeVector(
      'heartbeat_reply',
      env(
        'env-heartbeat-reply',
        (e) => e.heartbeat = pb.Heartbeat(atMs: Int64(ts + 6000), reply: true),
      ),
    ),
  ];
}

// ------------------------------------------------------------ op payload 向量
// 构造方式逐一对应 sync_engine.dart 的 appendOp 调用点:
//  - msg 直发/编辑:_chatToProto(msg) 原样落库(op_seq=0,无
//    conv_peer/sender/group_id,read 恒不写);
//  - msg 出向镜像:_chatToProto + conv_peer + sender,op_seq 归零;
//  - msg 群扇出:_chatToProto + sender + group_id,op_seq 归零;
//  - msg 入向镜像转发:手工子集字段 + conv_peer + sender,op_seq 归零;
//  - delete 直发:conv_peer 留空;镜像填 conv_peer;群填 group_id;
//  - group/profile:定义原样落库(op_seq=0);
//  - receipt/reaction 源端:原样落库(op_seq=0);转发给自设备时
//    保留来源 op_seq(见 *_forwarded_keeps_source_op_seq);
//  - noop:opsSince 对过期 delete/clear 合成的占位,空 payload,
//    从不真正落库。

List<Map<String, Object?>> buildOpPayloads() {
  return [
    opPayloadVector(
      'msg_text',
      Op.typeMsg,
      pb.ChatMessage(
        msgId: 'msg-text-001',
        lamport: Int64(1),
        createdAtMs: Int64(ts),
        kind: Message.kindText,
        text: '你好 LittleLaw 👋',
        entities: entitiesJson,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'msg_file',
      Op.typeMsg,
      pb.ChatMessage(
        msgId: 'msg-file-001',
        lamport: Int64(2),
        createdAtMs: Int64(ts + 1000),
        kind: Message.kindFile,
        text: '文件说明',
        fileId: 'file-002',
        fileName: 'data.bin',
        fileSize: Int64(987654321),
        fileSha256: shaHex,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'msg_edited',
      Op.typeMsg,
      pb.ChatMessage(
        msgId: 'msg-text-001',
        lamport: Int64(1),
        createdAtMs: Int64(ts),
        kind: Message.kindText,
        text: '你好 LittleLaw(已编辑)👋',
        entities: entitiesJson,
        edited: true,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'msg_mirror_outbound',
      Op.typeMsg,
      pb.ChatMessage(
        msgId: 'msg-mirror-001',
        lamport: Int64(4),
        createdAtMs: Int64(ts + 3000),
        kind: Message.kindText,
        text: '镜像消息',
        convPeer: friendId,
        sender: meId,
        entities: entitiesJson,
        expireAfterSec: 60,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    // 入向镜像转发子集:无 entities/expire/album/spoiler/edited/read。
    opPayloadVector(
      'msg_mirror_inbound_forward',
      Op.typeMsg,
      pb.ChatMessage(
        msgId: 'msg-inbound-001',
        lamport: Int64(6),
        createdAtMs: Int64(ts + 7000),
        kind: Message.kindText,
        text: '入向镜像',
        convPeer: friendId,
        sender: friendId,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'msg_group',
      Op.typeMsg,
      pb.ChatMessage(
        msgId: 'msg-group-001',
        lamport: Int64(5),
        createdAtMs: Int64(ts + 4000),
        kind: Message.kindText,
        text: '群消息',
        sender: meId,
        groupId: groupId,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'delete_single',
      Op.typeDelete,
      pb.ChatDeleted(msgIds: ['msg-text-001']).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'delete_clear_all',
      Op.typeDelete,
      pb.ChatDeleted(
        msgIds: ['msg-text-001', 'msg-file-001'],
        clearAll: true,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'delete_mirror',
      Op.typeDelete,
      pb.ChatDeleted(
        msgIds: ['msg-mirror-001'],
        convPeer: friendId,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'delete_group',
      Op.typeDelete,
      pb.ChatDeleted(
        msgIds: ['msg-group-001'],
        groupId: groupId,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'group_sync',
      Op.typeGroup,
      pb.GroupSync(
        groupId: groupId,
        name: '金标群',
        memberIds: [meId, friendId, selfId],
        createdAtMs: Int64(ts),
        avatarPng: groupAvatarBytes,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'group_sync_dissolved',
      Op.typeGroup,
      pb.GroupSync(
        groupId: groupId,
        name: '金标群',
        memberIds: [meId, friendId, selfId],
        createdAtMs: Int64(ts),
        dissolved: true,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'receipt_direct',
      Op.typeReceipt,
      pb.ReadReceipt(
        reader: meId,
        convPeer: friendId,
        msgIds: ['msg-inbound-001'],
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'receipt_group',
      Op.typeReceipt,
      pb.ReadReceipt(
        reader: meId,
        groupId: groupId,
        msgIds: ['msg-group-001'],
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    // 转发形态:_applyReadReceipt 把入向 rr 原样 appendOp,来源
    // op_seq(此处 5)留在 payload 里,重放时被目标序号覆盖。
    opPayloadVector(
      'receipt_forwarded_keeps_source_op_seq',
      Op.typeReceipt,
      pb.ReadReceipt(
        reader: friendId,
        convPeer: meId,
        msgIds: ['msg-text-001'],
        opSeq: Int64(5),
      ).writeToBuffer(),
      expectOpSeq: 5,
    ),
    opPayloadVector(
      'reaction_set',
      Op.typeReaction,
      pb.ReactionUpdate(
        msgId: 'msg-inbound-001',
        convPeer: friendId,
        deviceId: meId,
        emoji: '👍',
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'reaction_clear',
      Op.typeReaction,
      pb.ReactionUpdate(
        msgId: 'msg-inbound-001',
        convPeer: friendId,
        deviceId: meId,
        emoji: '',
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'reaction_forwarded_keeps_source_op_seq',
      Op.typeReaction,
      pb.ReactionUpdate(
        msgId: 'msg-text-001',
        convPeer: friendId,
        deviceId: friendId,
        emoji: '❤️',
        opSeq: Int64(6),
      ).writeToBuffer(),
      expectOpSeq: 6,
    ),
    opPayloadVector(
      'profile_avatar',
      Op.typeProfile,
      pb.ProfileUpdate(
        deviceName: '金标设备',
        avatarPng: avatarBytes,
      ).writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector(
      'profile_name_only',
      Op.typeProfile,
      pb.ProfileUpdate(deviceName: '金标设备').writeToBuffer(),
      expectOpSeq: 0,
    ),
    opPayloadVector('noop_empty', Op.typeNoop, Uint8List(0), expectOpSeq: null),
  ];
}

// ------------------------------------------------------------ 场景 rig
// 真实 Identity(固定 deviceId)/Store/SyncEngine,外部传输链路模拟
// 对端信封流(与 core/test/batch2_sync_test.dart 同法)。出向信封只
// 摘要确定性字段:随机信封 UUID 与本机 epoch 不记录(epoch 只记
// 是否为正且 <2^62)。

class Rig {
  Rig(this.dir, this.identity, this.store, this.sync);

  final Directory dir;
  final Identity identity;
  final Store store;
  final SyncEngine sync;
  final incoming = <String, StreamController<pb.Envelope>>{};
  final outgoing = <String, List<pb.Envelope>>{};

  static Future<Rig> create({List<String> peers = const [friendId]}) async {
    final dir = Directory.systemTemp.createTempSync('ll_sync_golden_');
    // 先生成身份,再把 meta 里的 deviceId 固定为种子并重载,
    // 使会话 ID 等派生值确定;证书本身不参与同步场景。
    await Identity.loadOrCreate(dir.path, deviceName: '金标本机');
    final metaFile = File('${dir.path}/identity.json');
    final meta =
        jsonDecode(await metaFile.readAsString()) as Map<String, dynamic>;
    meta['deviceId'] = meId;
    await metaFile.writeAsString(jsonEncode(meta));
    final identity = await Identity.loadOrCreate(dir.path);
    check(identity.deviceId == meId, 'rig identity deviceId fixed');

    final store = Store()..open('${dir.path}/chat.db');
    store.selfDeviceId = meId;
    final sync = SyncEngine(identity: identity, store: store);
    for (final peerId in peers) {
      store.upsertPeer(
        Peer(
          deviceId: peerId,
          deviceName: peerId,
          platform: 'test',
          certFingerprint: 'fp-$peerId',
          token: 'token-$peerId',
          pairedAtMs: ts,
        ),
      );
    }
    return Rig(dir, identity, store, sync);
  }

  Future<void> pump() => Future<void>.delayed(const Duration(milliseconds: 25));

  Future<void> attach(String peerId) async {
    final ctl = StreamController<pb.Envelope>();
    incoming[peerId] = ctl;
    outgoing[peerId] = [];
    final sink = sync.attachExternalTransport(peerId, ctl.stream);
    sink.stream.listen(outgoing[peerId]!.add);
    await pump();
    outgoing[peerId]!.clear(); // 丢弃建链 Hello
  }

  Future<void> send(String peerId, pb.Envelope env) async {
    incoming[peerId]!.add(env);
    await pump();
  }

  /// 取走并清空某对端的出向信封摘要。
  List<Map<String, Object?>> drainOutgoing(String peerId) {
    // 原地 clear:监听 tear-off 绑的是 attach 时的 list 对象,
    // 换新 list 会让后续信封继续进旧表。
    final list = outgoing[peerId] ?? <pb.Envelope>[];
    final summary = [for (final e in list) outgoingSummary(e)];
    list.clear();
    return summary;
  }

  int myApplied(String peerId) => store.getPeer(peerId)!.myAppliedSeq;
  int peerApplied(String peerId) => store.getPeer(peerId)!.peerAppliedSeq;
  int peerEpoch(String peerId) => store.getPeer(peerId)!.peerEpoch;
  bool msgExists(String msgId) => store.getMessage(msgId) != null;

  Future<void> dispose() async {
    await sync.dispose();
    for (final c in incoming.values) {
      await c.close();
    }
    store.dispose();
    try {
      dir.deleteSync(recursive: true);
    } catch (_) {}
  }
}

Map<String, Object?> outgoingSummary(pb.Envelope e) {
  return switch (e.whichPayload()) {
    pb.Envelope_Payload.hello => {
      'payload': 'hello',
      'applied_peer_seq': e.hello.appliedPeerSeq.toInt(),
      'epoch_positive_lt_2_62':
          e.hello.epoch.toInt() > 0 && e.hello.epoch.toInt() < (1 << 62),
    },
    pb.Envelope_Payload.syncAck => {
      'payload': 'sync_ack',
      'applied_peer_seq': e.syncAck.appliedPeerSeq.toInt(),
    },
    pb.Envelope_Payload.chat => {
      'payload': 'chat',
      'op_seq': e.chat.opSeq.toInt(),
    },
    pb.Envelope_Payload.chatDeleted => {
      'payload': 'chat_deleted',
      'op_seq': e.chatDeleted.opSeq.toInt(),
    },
    pb.Envelope_Payload.noop => {
      'payload': 'noop',
      'op_seq': e.noop.opSeq.toInt(),
    },
    _ => {'payload': payloadName(e)},
  };
}

pb.Envelope incomingChat(String msgId, int opSeq, {int lamport = 1}) =>
    pb.Envelope(
      id: 'env-in-$msgId-$opSeq',
      chat: pb.ChatMessage(
        msgId: msgId,
        opSeq: Int64(opSeq),
        lamport: Int64(lamport),
        createdAtMs: Int64(ts),
        kind: Message.kindText,
        text: 'hi $msgId',
      ),
    );

pb.Envelope incomingHello(int cursor, int epoch) => pb.Envelope(
  id: 'env-in-hello-$cursor-$epoch',
  hello: pb.Hello(appliedPeerSeq: Int64(cursor), epoch: Int64(epoch)),
);

/// 场景步骤:action 描述 + 该步之后实测的 expected(先断言再记录)。
Map<String, Object?> step(
  Map<String, Object?> action,
  Map<String, Object?> actual,
  Map<String, Object?> expected,
  String what,
) {
  checkEq(actual, expected, what);
  return {...action, 'expected': actual};
}

// ------------------------------------------------------------ 场景

Future<List<Map<String, Object?>>> buildScenarios() async {
  final scenarios = <Map<String, Object?>>[];

  // 游标连续前缀与空洞:先到 3 游标停 0 并回 Hello 请重放;
  // 补 1 前进到 1;补 2 前进到 3(3 已在集合中)。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingChat('msg-gap-3', 3, lamport: 3));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 3,
            'msg_id': 'msg-gap-3',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'msg_exists': rig.msgExists('msg-gap-3'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 0,
            'msg_exists': true,
            'outgoing': [
              {
                'payload': 'hello',
                'applied_peer_seq': 0,
                'epoch_positive_lt_2_62': true,
              },
            ],
          },
          'gap seq3 first',
        ),
      );
      await rig.send(friendId, incomingChat('msg-gap-1', 1, lamport: 1));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-gap-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 1,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 1},
            ],
          },
          'gap fill seq1',
        ),
      );
      await rig.send(friendId, incomingChat('msg-gap-2', 2, lamport: 2));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 2,
            'msg_id': 'msg-gap-2',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'all_msgs_exist':
                rig.msgExists('msg-gap-1') &&
                rig.msgExists('msg-gap-2') &&
                rig.msgExists('msg-gap-3'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 3,
            'all_msgs_exist': true,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 3},
            ],
          },
          'gap fill seq2 jumps to 3',
        ),
      );
      scenarios.add({
        'name': 'cursor_contiguous_prefix_gap',
        'steps': steps,
        'expected': {'my_applied_seq': 3},
      });
    } finally {
      await rig.dispose();
    }
  }

  // 重复 op 去重:同 op_seq+同 msg_id 重投不重复落库、不重复 ACK;
  // 同 op_seq 换新 msg_id 时业务仍落库(去重键是 msg_id),
  // 但游标不回退、不再 ACK。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final convId = Store.convIdFor(meId, friendId);
      int convCount() => rig.store.listMessages(convId, limit: 100).length;
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingChat('msg-dup-1', 1));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-dup-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'conv_msg_count': convCount(),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 1,
            'conv_msg_count': 1,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 1},
            ],
          },
          'dup first delivery',
        ),
      );
      await rig.send(friendId, incomingChat('msg-dup-1', 1));
      steps.add(
        step(
          {
            'action': 'incoming_chat_redeliver_same_op',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-dup-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'conv_msg_count': convCount(),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {'my_applied_seq': 1, 'conv_msg_count': 1, 'outgoing': []},
          'dup redeliver same msg',
        ),
      );
      await rig.send(friendId, incomingChat('msg-dup-2', 2, lamport: 2));
      rig.drainOutgoing(friendId);
      await rig.send(friendId, incomingChat('msg-dup-2-alt', 2, lamport: 2));
      steps.add(
        step(
          {
            'action': 'incoming_chat_same_op_seq_new_msg_id',
            'peer': friendId,
            'op_seq': 2,
            'msg_id': 'msg-dup-2-alt',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'conv_msg_count': convCount(),
            'alt_msg_exists': rig.msgExists('msg-dup-2-alt'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 2,
            'conv_msg_count': 3,
            'alt_msg_exists': true,
            'outgoing': [],
          },
          'dup op_seq new msg_id still inserted',
        ),
      );
      scenarios.add({
        'name': 'duplicate_op_dedup',
        'steps': steps,
        'expected': {'my_applied_seq': 2, 'conv_msg_count': 3},
      });
    } finally {
      await rig.dispose();
    }
  }

  // epoch 首次记录:只记 peer_epoch,不重置既有游标;
  // Hello 游标本身照常应用(peer_applied_seq 按回报值落账)并重放。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      await rig.sync.sendText(friendId, 'before'); // 我方 op seq=1
      rig.store.setMyAppliedSeq(friendId, 5);
      rig.drainOutgoing(friendId);
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingHello(0, 111));
      steps.add(
        step(
          {
            'action': 'incoming_hello',
            'peer': friendId,
            'applied_peer_seq': 0,
            'epoch': 111,
            'preset_my_applied_seq': 5,
          },
          {
            'peer_epoch': rig.peerEpoch(friendId),
            'my_applied_seq': rig.myApplied(friendId),
            'peer_applied_seq': rig.peerApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'peer_epoch': 111,
            'my_applied_seq': 5,
            'peer_applied_seq': 0,
            'outgoing': [
              {'payload': 'chat', 'op_seq': 1},
            ],
          },
          'epoch first record',
        ),
      );
      scenarios.add({
        'name': 'epoch_first_record_no_reset',
        'steps': steps,
        'expected': {'peer_epoch': 111, 'my_applied_seq': 5},
      });
    } finally {
      await rig.dispose();
    }
  }

  // epoch 变化:双向游标清零、回报游标不可信按 0、全量重放我方
  // ops、回发 Hello(游标 0)请对端从 0 重放;新序号空间 seq=1
  // 随后可正常推进。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      await rig.sync.sendText(friendId, 'before'); // 我方 op seq=1
      rig.store.setPeerEpoch(friendId, 111);
      rig.store.setMyAppliedSeq(friendId, 5);
      rig.store.setPeerAppliedSeq(friendId, 5);
      rig.drainOutgoing(friendId);
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingHello(99, 222));
      steps.add(
        step(
          {
            'action': 'incoming_hello',
            'peer': friendId,
            'applied_peer_seq': 99,
            'epoch': 222,
            'preset_peer_epoch': 111,
            'preset_my_applied_seq': 5,
            'preset_peer_applied_seq': 5,
          },
          {
            'peer_epoch': rig.peerEpoch(friendId),
            'my_applied_seq': rig.myApplied(friendId),
            'peer_applied_seq': rig.peerApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'peer_epoch': 222,
            'my_applied_seq': 0,
            'peer_applied_seq': 0,
            'outgoing': [
              {
                'payload': 'hello',
                'applied_peer_seq': 0,
                'epoch_positive_lt_2_62': true,
              },
              {'payload': 'chat', 'op_seq': 1},
            ],
          },
          'epoch change resets',
        ),
      );
      await rig.send(friendId, incomingChat('msg-new-era-1', 1));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-new-era-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'msg_exists': rig.msgExists('msg-new-era-1'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 1,
            'msg_exists': true,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 1},
            ],
          },
          'epoch change new seq space',
        ),
      );
      scenarios.add({
        'name': 'epoch_change_resets_cursors',
        'steps': steps,
        'expected': {
          'peer_epoch': 222,
          'my_applied_seq': 1,
          'peer_applied_seq': 0,
        },
      });
    } finally {
      await rig.dispose();
    }
  }

  // epoch=0(旧端)/负数(非法):不记录、不重置。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      rig.store.setPeerEpoch(friendId, 111);
      rig.store.setMyAppliedSeq(friendId, 5);
      final steps = <Map<String, Object?>>[];
      for (final epoch in [0, -7]) {
        await rig.send(friendId, incomingHello(0, epoch));
        rig.drainOutgoing(friendId);
        steps.add(
          step(
            {
              'action': 'incoming_hello',
              'peer': friendId,
              'applied_peer_seq': 0,
              'epoch': epoch,
              'preset_peer_epoch': 111,
              'preset_my_applied_seq': 5,
            },
            {
              'peer_epoch': rig.peerEpoch(friendId),
              'my_applied_seq': rig.myApplied(friendId),
            },
            {'peer_epoch': 111, 'my_applied_seq': 5},
            'epoch $epoch ignored',
          ),
        );
      }
      scenarios.add({
        'name': 'epoch_zero_or_negative_legacy_ignored',
        'steps': steps,
        'expected': {'peer_epoch': 111, 'my_applied_seq': 5},
      });
    } finally {
      await rig.dispose();
    }
  }

  // epoch 变化同时清掉乱序已应用集合:变化前见过的 seq=2 不得
  // 在新序号空间里被当作已应用(补 1 后游标只到 1,重投 2 才到 2)。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingChat('msg-era-old-2', 2, lamport: 2));
      rig.drainOutgoing(friendId); // 空洞 Hello
      await rig.send(friendId, incomingHello(0, 111));
      rig.drainOutgoing(friendId);
      await rig.send(friendId, incomingHello(0, 222));
      steps.add(
        step(
          {
            'action': 'epoch_change_after_gap',
            'peer': friendId,
            'seen_op_seq_before_change': 2,
            'epoch_from': 111,
            'epoch_to': 222,
          },
          {
            'peer_epoch': rig.peerEpoch(friendId),
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'peer_epoch': 222,
            'my_applied_seq': 0,
            'outgoing': [
              {
                'payload': 'hello',
                'applied_peer_seq': 0,
                'epoch_positive_lt_2_62': true,
              },
            ],
          },
          'epoch change clears applied set',
        ),
      );
      await rig.send(friendId, incomingChat('msg-era-new-1', 1));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-era-new-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 1,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 1},
            ],
          },
          'epoch cleared set seq1 only to 1',
        ),
      );
      await rig.send(friendId, incomingChat('msg-era-new-2', 2, lamport: 2));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 2,
            'msg_id': 'msg-era-new-2',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 2,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 2},
            ],
          },
          'epoch cleared set seq2 redelivered',
        ),
      );
      scenarios.add({
        'name': 'epoch_change_clears_applied_set',
        'steps': steps,
        'expected': {'peer_epoch': 222, 'my_applied_seq': 2},
      });
    } finally {
      await rig.dispose();
    }
  }

  // 超大/负游标拒绝:不记录、不压缩 ops、不标送达;重放按钳制值
  // (超大→已发最大,无可重放)。合法游标随后正常生效。
  // clampPeerCursor 本身只做钳制,与"整体不采信"分开冻结。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final msg = await rig.sync.sendText(friendId, 'pending');
      rig.drainOutgoing(friendId);
      int opsLeft() => rig.store.opsSince(friendId, 0).length;
      int sendState() => rig.store.getMessage(msg.msgId)!.sendState;
      final steps = <Map<String, Object?>>[];
      steps.add(
        step(
          {
            'action': 'clamp_peer_cursor',
            'peer': friendId,
            'max_issued_seq': 1,
          },
          {
            'clamp_999999': rig.store.clampPeerCursor(friendId, 999999),
            'clamp_2': rig.store.clampPeerCursor(friendId, 2),
            'clamp_1': rig.store.clampPeerCursor(friendId, 1),
            'clamp_0': rig.store.clampPeerCursor(friendId, 0),
            'clamp_-5': rig.store.clampPeerCursor(friendId, -5),
          },
          {
            'clamp_999999': 1,
            'clamp_2': 1,
            'clamp_1': 1,
            'clamp_0': 0,
            'clamp_-5': 0,
          },
          'clamp peer cursor',
        ),
      );
      await rig.send(friendId, incomingHello(999999, 0));
      steps.add(
        step(
          {
            'action': 'incoming_hello_oversized_cursor',
            'peer': friendId,
            'applied_peer_seq': 999999,
            'epoch': 0,
          },
          {
            'peer_applied_seq': rig.peerApplied(friendId),
            'ops_remaining': opsLeft(),
            'send_state': sendState(),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'peer_applied_seq': 0,
            'ops_remaining': 1,
            'send_state': Message.sendSending,
            'outgoing': [],
          },
          'oversized hello cursor rejected',
        ),
      );
      await rig.send(
        friendId,
        pb.Envelope(
          id: 'env-in-ack-negative',
          syncAck: pb.SyncAck(appliedPeerSeq: Int64(-5)),
        ),
      );
      steps.add(
        step(
          {
            'action': 'incoming_sync_ack_negative_cursor',
            'peer': friendId,
            'applied_peer_seq': -5,
          },
          {
            'peer_applied_seq': rig.peerApplied(friendId),
            'ops_remaining': opsLeft(),
            'send_state': sendState(),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'peer_applied_seq': 0,
            'ops_remaining': 1,
            'send_state': Message.sendSending,
            'outgoing': [],
          },
          'negative ack cursor rejected',
        ),
      );
      await rig.send(
        friendId,
        pb.Envelope(
          id: 'env-in-ack-oversized',
          syncAck: pb.SyncAck(appliedPeerSeq: Int64(2)),
        ),
      );
      steps.add(
        step(
          {
            'action': 'incoming_sync_ack_oversized_cursor',
            'peer': friendId,
            'applied_peer_seq': 2,
            'max_issued_seq': 1,
          },
          {
            'peer_applied_seq': rig.peerApplied(friendId),
            'ops_remaining': opsLeft(),
            'send_state': sendState(),
          },
          {
            'peer_applied_seq': 0,
            'ops_remaining': 1,
            'send_state': Message.sendSending,
          },
          'oversized ack cursor rejected',
        ),
      );
      await rig.send(
        friendId,
        pb.Envelope(
          id: 'env-in-ack-valid',
          syncAck: pb.SyncAck(appliedPeerSeq: Int64(1)),
        ),
      );
      steps.add(
        step(
          {
            'action': 'incoming_sync_ack_valid_cursor',
            'peer': friendId,
            'applied_peer_seq': 1,
          },
          {
            'peer_applied_seq': rig.peerApplied(friendId),
            'ops_remaining': opsLeft(),
            'send_state': sendState(),
          },
          {
            'peer_applied_seq': 1,
            'ops_remaining': 0,
            'send_state': Message.sendOk,
          },
          'valid ack cursor applied',
        ),
      );
      scenarios.add({
        'name': 'oversized_and_negative_cursor_rejected',
        'steps': steps,
        'expected': {'peer_applied_seq': 1, 'ops_remaining': 0},
      });
    } finally {
      await rig.dispose();
    }
  }

  // lamport observe/next:水位持久推进,低值/负值 observe 不回退,
  // 入向消息 observe 后本地 next 越过它,清空会话水位不丢。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final convId = Store.convIdFor(meId, friendId);
      final steps = <Map<String, Object?>>[];
      final returns = <int>[];
      returns.add(rig.store.nextLamport(convId)); // 1
      returns.add(rig.store.nextLamport(convId)); // 2
      rig.store.observeLamport(convId, 10);
      returns.add(rig.store.nextLamport(convId)); // 11
      rig.store.observeLamport(convId, 5); // 低值不回退
      returns.add(rig.store.nextLamport(convId)); // 12
      rig.store.observeLamport(convId, -3); // 负值忽略
      returns.add(rig.store.nextLamport(convId)); // 13
      steps.add(
        step(
          {
            'action': 'store_next_observe_sequence',
            'conv_id': convId,
            'observe_values': [10, 5, -3],
          },
          {'next_lamport_returns': returns},
          {
            'next_lamport_returns': [1, 2, 11, 12, 13],
          },
          'lamport observe/next',
        ),
      );
      await rig.send(friendId, incomingChat('msg-lamport-20', 1, lamport: 20));
      rig.drainOutgoing(friendId);
      final afterIncoming = rig.store.nextLamport(convId); // 21
      rig.store.clearConversation(convId);
      final afterClear = rig.store.nextLamport(convId); // 22,水位不丢
      steps.add(
        step(
          {
            'action': 'incoming_chat_then_clear',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-lamport-20',
            'lamport': 20,
          },
          {
            'next_after_incoming': afterIncoming,
            'msg_exists_after_clear': rig.msgExists('msg-lamport-20'),
            'next_after_clear': afterClear,
          },
          {
            'next_after_incoming': 21,
            'msg_exists_after_clear': false,
            'next_after_clear': 22,
          },
          'lamport watermark survives clear',
        ),
      );
      scenarios.add({
        'name': 'lamport_observe_next',
        'steps': steps,
        'expected': {'next_lamport_after_clear': 22},
      });
    } finally {
      await rig.dispose();
    }
  }

  // 墓碑:删除后同 msg_id 重投不复活;删除先于消息到达时,
  // 迟到消息同样不落库。游标照常推进。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingChat('msg-tomb-1', 1));
      rig.drainOutgoing(friendId);
      await rig.send(
        friendId,
        pb.Envelope(
          id: 'env-in-delete-tomb-1',
          chatDeleted: pb.ChatDeleted(opSeq: Int64(2), msgIds: ['msg-tomb-1']),
        ),
      );
      rig.drainOutgoing(friendId);
      steps.add(
        step(
          {
            'action': 'incoming_chat_then_delete',
            'peer': friendId,
            'msg_id': 'msg-tomb-1',
            'chat_op_seq': 1,
            'delete_op_seq': 2,
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'msg_exists': rig.msgExists('msg-tomb-1'),
          },
          {'my_applied_seq': 2, 'msg_exists': false},
          'tombstone delete applied',
        ),
      );
      await rig.send(friendId, incomingChat('msg-tomb-1', 3));
      steps.add(
        step(
          {
            'action': 'incoming_chat_redeliver_after_delete',
            'peer': friendId,
            'op_seq': 3,
            'msg_id': 'msg-tomb-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'msg_exists': rig.msgExists('msg-tomb-1'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 3,
            'msg_exists': false,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 3},
            ],
          },
          'tombstone no resurrect',
        ),
      );
      await rig.send(
        friendId,
        pb.Envelope(
          id: 'env-in-delete-late-1',
          chatDeleted: pb.ChatDeleted(opSeq: Int64(4), msgIds: ['msg-late-1']),
        ),
      );
      rig.drainOutgoing(friendId);
      await rig.send(friendId, incomingChat('msg-late-1', 5, lamport: 5));
      steps.add(
        step(
          {
            'action': 'incoming_delete_before_chat',
            'peer': friendId,
            'msg_id': 'msg-late-1',
            'delete_op_seq': 4,
            'chat_op_seq': 5,
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'msg_exists': rig.msgExists('msg-late-1'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 5,
            'msg_exists': false,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 5},
            ],
          },
          'tombstone delete before arrival',
        ),
      );
      scenarios.add({
        'name': 'tombstone_no_resurrect',
        'steps': steps,
        'expected': {
          'my_applied_seq': 5,
          'msg_tomb_1_exists': false,
          'msg_late_1_exists': false,
        },
      });
    } finally {
      await rig.dispose();
    }
  }

  // 过期 delete/clear opsSince 变 noop 占位:msg 不过期,
  // created_ms=0 的老行不过期,未过期 delete 原样返回;
  // 经 Hello 重放时 noop 信封只带 op_seq 推进对端游标。
  {
    final rig = await Rig.create();
    try {
      final chatPayload = pb.ChatMessage(
        msgId: 'msg-exp-1',
        lamport: Int64(1),
        createdAtMs: Int64(ts),
        kind: Message.kindText,
        text: '过期场景消息',
      ).writeToBuffer();
      final seqs = <int>[
        rig.store.appendOp(friendId, Op.typeMsg, chatPayload),
        rig.store.appendOp(
          friendId,
          Op.typeDelete,
          pb.ChatDeleted(msgIds: ['msg-old-1']).writeToBuffer(),
        ),
        rig.store.appendOp(
          friendId,
          Op.typeClear,
          pb.ChatDeleted(clearAll: true).writeToBuffer(),
        ),
        rig.store.appendOp(
          friendId,
          Op.typeDelete,
          pb.ChatDeleted(msgIds: ['msg-legacy-1']).writeToBuffer(),
        ),
        rig.store.appendOp(
          friendId,
          Op.typeDelete,
          pb.ChatDeleted(msgIds: ['msg-fresh-1']).writeToBuffer(),
        ),
      ];
      checkEq(seqs, [1, 2, 3, 4, 5], 'expired scenario op seqs');
      // 模拟时间流逝:seq1-3 超过 delete TTL,seq4 为 created_ms=0
      // 的老库行,seq5 保持新鲜。直接改 ops.created_ms 是唯一
      // 不等真实 48h 的办法,opsSince 本身走真实 Store 代码。
      final db = sqlite.sqlite3.open('${rig.dir.path}/chat.db');
      try {
        final expiredAt =
            DateTime.now().millisecondsSinceEpoch - Store.deleteOpTtlMs - 60000;
        db.execute(
          'UPDATE ops SET created_ms=? WHERE peer_id=? AND pseq IN (1,2,3)',
          [expiredAt, friendId],
        );
        db.execute('UPDATE ops SET created_ms=0 WHERE peer_id=? AND pseq=4', [
          friendId,
        ]);
      } finally {
        db.close();
      }
      List<Map<String, Object?>> opsSummary(int since) => [
        for (final op in rig.store.opsSince(friendId, since))
          {
            'seq': op.seq,
            'type': op.type,
            'payload_empty': op.payload.isEmpty,
            'payload_len': op.payload.length,
          },
      ];
      final steps = <Map<String, Object?>>[];
      final since0 = opsSummary(0);
      // payload_len 由固定 payload 决定;断言类型/空占位后记录实测长度。
      checkEq(
        [for (final o in since0) o['type']],
        ['msg', 'noop', 'noop', 'delete', 'delete'],
        'expired opsSince types',
      );
      checkEq(
        [for (final o in since0) o['payload_empty']],
        [false, true, true, false, false],
        'expired opsSince payload emptiness',
      );
      steps.add({
        'action': 'store_ops_since',
        'peer': friendId,
        'since_seq': 0,
        'delete_op_ttl_ms': Store.deleteOpTtlMs,
        'backdated_seqs': [1, 2, 3],
        'legacy_created_ms_zero_seq': 4,
        'expected': {'ops': since0},
      });
      final since2 = opsSummary(2);
      checkEq(
        [for (final o in since2) '${o['seq']}:${o['type']}'],
        ['3:noop', '4:delete', '5:delete'],
        'expired opsSince since 2',
      );
      steps.add({
        'action': 'store_ops_since',
        'peer': friendId,
        'since_seq': 2,
        'expected': {'ops': since2},
      });
      await rig.attach(friendId);
      await rig.send(friendId, incomingHello(0, 0));
      steps.add(
        step(
          {
            'action': 'incoming_hello_replay_expired_ops',
            'peer': friendId,
            'applied_peer_seq': 0,
            'epoch': 0,
          },
          {'outgoing': rig.drainOutgoing(friendId)},
          {
            'outgoing': [
              {'payload': 'chat', 'op_seq': 1},
              {'payload': 'noop', 'op_seq': 2},
              {'payload': 'noop', 'op_seq': 3},
              {'payload': 'chat_deleted', 'op_seq': 4},
              {'payload': 'chat_deleted', 'op_seq': 5},
            ],
          },
          'expired ops replay as noop envelopes',
        ),
      );
      scenarios.add({
        'name': 'expired_delete_ops_since_noop',
        'steps': steps,
        'expected': {
          'ops_since_0_types': ['msg', 'noop', 'noop', 'delete', 'delete'],
        },
      });
    } finally {
      await rig.dispose();
    }
  }

  // op_seq=0 入向消息:业务落库但不推进游标、不 ACK(旧端/无序号
  // 形态);随后 seq=1 正常推进。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, incomingChat('msg-zero-seq', 0));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 0,
            'msg_id': 'msg-zero-seq',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'msg_exists': rig.msgExists('msg-zero-seq'),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {'my_applied_seq': 0, 'msg_exists': true, 'outgoing': []},
          'op_seq zero no cursor advance',
        ),
      );
      await rig.send(friendId, incomingChat('msg-seq-1', 1));
      steps.add(
        step(
          {
            'action': 'incoming_chat',
            'peer': friendId,
            'op_seq': 1,
            'msg_id': 'msg-seq-1',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 1,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 1},
            ],
          },
          'op_seq one advances after zero',
        ),
      );
      scenarios.add({
        'name': 'op_seq_zero_no_cursor_advance',
        'steps': steps,
        'expected': {'my_applied_seq': 1},
      });
    } finally {
      await rig.dispose();
    }
  }

  // 空 ProfileUpdate(名称与头像皆空)不推进游标、不触发空洞 Hello:
  // 该序号在连续前缀里形成永久空洞,后续 seq 只能推进到空洞前。
  // 如实冻结现版行为(_handleIncoming 的 profile 分支)。
  {
    final rig = await Rig.create();
    try {
      await rig.attach(friendId);
      pb.Envelope profile(int opSeq, String name) => pb.Envelope(
        id: 'env-in-profile-$opSeq',
        profileUpdate: pb.ProfileUpdate(deviceName: name, opSeq: Int64(opSeq)),
      );
      final steps = <Map<String, Object?>>[];
      await rig.send(friendId, profile(1, ''));
      steps.add(
        step(
          {
            'action': 'incoming_profile_update_empty',
            'peer': friendId,
            'op_seq': 1,
            'device_name': '',
            'avatar_empty': true,
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {'my_applied_seq': 0, 'outgoing': []},
          'empty profile no advance',
        ),
      );
      await rig.send(friendId, profile(1, 'Friend'));
      steps.add(
        step(
          {
            'action': 'incoming_profile_update_named',
            'peer': friendId,
            'op_seq': 1,
            'device_name': 'Friend',
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 1,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 1},
            ],
          },
          'named profile advances',
        ),
      );
      await rig.send(friendId, profile(3, ''));
      await rig.send(friendId, profile(2, 'Friend'));
      steps.add(
        step(
          {
            'action': 'incoming_empty_profile_seq3_then_named_seq2',
            'peer': friendId,
            'empty_op_seq': 3,
            'named_op_seq': 2,
          },
          {
            'my_applied_seq': rig.myApplied(friendId),
            'outgoing': rig.drainOutgoing(friendId),
          },
          {
            'my_applied_seq': 2,
            'outgoing': [
              {'payload': 'sync_ack', 'applied_peer_seq': 2},
            ],
          },
          'empty profile leaves permanent gap at 3',
        ),
      );
      scenarios.add({
        'name': 'empty_profile_no_cursor_advance',
        'steps': steps,
        'expected': {'my_applied_seq': 2},
      });
    } finally {
      await rig.dispose();
    }
  }

  return scenarios;
}

// ------------------------------------------------------------ 自验与主入口

/// op payload 经真实 Store 落库再 opsSince 取回,类型与字节不变
/// (noop 除外:它从不落库,是 opsSince 合成的占位)。
Future<void> verifyOpPayloadStoreRoundtrip(
  List<Map<String, Object?>> opPayloads,
) async {
  final rig = await Rig.create();
  try {
    final stored = [
      for (final v in opPayloads)
        if (v['type'] != Op.typeNoop) v,
    ];
    for (final v in stored) {
      rig.store.appendOp(
        friendId,
        v['type']! as String,
        unhex(v['hex']! as String),
      );
    }
    final ops = rig.store.opsSince(friendId, 0);
    checkEq(ops.length, stored.length, 'op payload store roundtrip count');
    for (var i = 0; i < ops.length; i++) {
      checkEq(ops[i].seq, i + 1, 'op payload store roundtrip seq $i');
      checkEq(ops[i].type, stored[i]['type'], 'op payload roundtrip type $i');
      check(
        bytesEq(ops[i].payload, unhex(stored[i]['hex']! as String)),
        'op payload store roundtrip bytes ${stored[i]['name']}',
      );
    }
  } finally {
    await rig.dispose();
  }
}

Future<void> main(List<String> args) async {
  final outPath = args.isNotEmpty
      ? args[0]
      : '../native/llcore/tests/golden/sync_vectors.json';

  final envelopes = buildEnvelopes();
  final opPayloads = buildOpPayloads();

  // 名称唯一性(金标引用靠 name)。
  for (final (label, list) in [
    ('envelopes', envelopes),
    ('opPayloads', opPayloads),
  ]) {
    final names = [for (final v in list) v['name']];
    checkEq(names.toSet().length, names.length, '$label names unique');
  }

  await verifyOpPayloadStoreRoundtrip(opPayloads);
  final scenarios = await buildScenarios();
  final scenarioNames = [for (final s in scenarios) s['name']];
  checkEq(
    scenarioNames.toSet().length,
    scenarioNames.length,
    'scenario names unique',
  );

  final vectors = {
    'version': 1,
    '_meta': {
      'generated_by': 'core/tool/gen_sync_golden.dart (Dart 现版实现)',
      'note':
          '全部为固定测试种子,非真实用户材料。信封/op payload 已解码'
          '重编码逐字节自验;op payload 已经真实 Store 落库取回自验;'
          '场景期望由真实 Store/SyncEngine 跑出并与手工推导常量断言。'
          '随机信封 UUID/本机 epoch/消息 UUID 与创建时间不记录。',
      'seeds': {
        'me_id': meId,
        'friend_id': friendId,
        'self_id': selfId,
        'group_id': groupId,
        'timestamp_ms': ts,
      },
      'known_quirks': [
        'receipt/reaction 转发落库 payload 保留来源 op_seq,不归零',
        '入向镜像转发 ChatMessage 只带子集字段,无 entities/expire/'
            'album/spoiler/edited/read',
        '空 ProfileUpdate(名称与头像皆空)不推进游标,形成空洞',
        '同 op_seq 换新 msg_id 重投业务仍落库,去重键是 msg_id',
        'created_ms=0 的 delete op 永不过期,不变 noop',
      ],
    },
    'envelopes': envelopes,
    'opPayloads': opPayloads,
    'scenarios': scenarios,
  };

  final out = File(outPath);
  await out.parent.create(recursive: true);
  await out.writeAsString(
    '${const JsonEncoder.withIndent('  ').convert(vectors)}\n',
  );
  stdout.writeln('wrote $outPath (${await out.length()} bytes)');
  stdout.writeln(
    'envelopes=${envelopes.length} opPayloads=${opPayloads.length} '
    'scenarios=${scenarios.length}',
  );
  stdout.writeln('self-checks: all passed');
  // SyncEngine 空闲清扫定时器会让进程不自然退出。
  exit(0);
}
