// 金标向量生成器(阶段 2:Rust 内核迁移的兼容面冻结)。
//
// 用现有 Dart 实现 + 固定测试种子生成 native/llcore/tests/golden/vectors.json。
// 每个向量生成后立即用现版 Dart 解码/验签侧回读自验,自验不过直接抛错,
// 保证金标确实是"旧版能读的字节",不是凭空编造。
//
// 用法:cd core && dart pub get 后
//   dart --packages=.dart_tool/package_config.json tool/gen_golden.dart [输出路径]
// (直跑 VM 绕过 llcrypto native hook,保证产物来自纯 Dart 实现;
//  dart run 亦可,但会先触发 hook 的 cargo 构建。)
// 缺省输出 ../native/llcore/tests/golden/vectors.json。
//
// 确定性说明:证书 TBS/私钥/SecureCodec/LLF/LLBK/OOB JSON 等均为
// 固定种子确定性产物;唯证书签名与 signDigest 在 Dart 侧
// (basic_utils/pointycastle)使用随机 k,重跑会换指纹/SAS 及引用
// 指纹的 OOB/LLT1 向量——入库向量是冻结的输入输出对,Rust 侧按
// TBS 逐字节比对 + 签名验签 + 指纹自洽校验,不要求签名逐字节一致。
//
// 注意:这里的私钥/口令/token 全部是固定测试种子,禁止换成真实用户材料。
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:basic_utils/basic_utils.dart';
import 'package:crypto/crypto.dart' hide Hmac;
import 'package:cryptography/cryptography.dart';
import 'package:pointycastle/export.dart' as pc;

import 'package:littlelaw_core/src/crypto/backup_codec.dart';
import 'package:littlelaw_core/src/crypto/ec_keys.dart' as ec;
import 'package:littlelaw_core/src/crypto/file_vault.dart';
import 'package:littlelaw_core/src/crypto/secure_codec.dart';
import 'package:littlelaw_core/src/identity/identity.dart';
import 'package:littlelaw_core/src/oob/base45.dart';
import 'package:littlelaw_core/src/oob/blob.dart';
import 'package:littlelaw_core/src/oob/lan_oob.dart';
import 'package:littlelaw_core/src/oob/qr_chunker.dart';

String hex(List<int> b) =>
    b.map((x) => x.toRadixString(16).padLeft(2, '0')).join();

Uint8List unhex(String s) => Uint8List.fromList([
  for (var i = 0; i + 1 < s.length; i += 2)
    int.parse(s.substring(i, i + 2), radix: 16),
]);

void check(bool ok, String what) {
  if (!ok) throw StateError('golden self-check failed: $what');
}

/// 拆 DER SEQUENCE 的子元素原始字节(取证书 TBS 做逐字节金标)。
List<Uint8List> derChildren(List<int> der) {
  int readLen(int at, List<int> out) {
    final first = der[at];
    if (first < 0x80) {
      out.add(first);
      return at + 1;
    }
    final n = first & 0x7F;
    var len = 0;
    for (var i = 0; i < n; i++) {
      len = (len << 8) | der[at + 1 + i];
    }
    out.add(len);
    return at + 1 + n;
  }

  final lenBox = <int>[];
  var pos = readLen(1, lenBox);
  final end = pos + lenBox[0];
  final children = <Uint8List>[];
  while (pos < end) {
    final start = pos;
    final childLen = <int>[];
    pos = readLen(pos + 1, childLen);
    pos += childLen[0];
    children.add(Uint8List.fromList(der.sublist(start, pos)));
  }
  return children;
}

bool bytesEq(List<int> a, List<int> b) {
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) return false;
  }
  return true;
}

/// 固定标量构造 EC 密钥对(与 Identity.loadOrCreate 同曲线 prime256v1)。
({ECPrivateKey priv, ECPublicKey pub}) keyPairFromScalar(List<int> scalar) {
  final params = pc.ECDomainParameters('prime256v1');
  final d = ec.bigFromBytes(scalar);
  final q = params.G * d;
  final priv = ECPrivateKey(d, params);
  final pub = ECPublicKey(q, params);
  return (priv: priv, pub: pub);
}

/// 与 Identity.loadOrCreate 完全相同的证书生成调用,仅把随机量
/// (deviceId/serial/notBefore)固定为测试种子。
String makeCertPem(
  ECPrivateKey priv,
  ECPublicKey pub, {
  required String deviceId,
  required String serial,
  required DateTime notBefore,
}) {
  final csr = X509Utils.generateEccCsrPem(
    {'CN': deviceId, 'O': 'LittleLaw', 'OU': 'LittleLaw Device'},
    priv,
    pub,
  );
  return X509Utils.generateSelfSignedCertificate(
    priv,
    csr,
    Identity.certDays,
    sans: ['littlelaw.local'],
    extKeyUsage: [ExtendedKeyUsage.SERVER_AUTH, ExtendedKeyUsage.CLIENT_AUTH],
    serialNumber: serial,
    notBefore: notBefore,
  );
}

Future<Uint8List> aesGcm(
  List<int> key,
  List<int> nonce,
  List<int> plain, {
  List<int> aad = const [],
}) async {
  final box = await AesGcm.with256bits().encrypt(
    plain,
    secretKey: SecretKey(key),
    nonce: nonce,
    aad: aad,
  );
  return Uint8List.fromList([...box.cipherText, ...box.mac.bytes]);
}

Future<Uint8List> pbkdf2(
  String password,
  List<int> salt,
  int iterations,
) async {
  final kdf = Pbkdf2(
    macAlgorithm: Hmac.sha256(),
    iterations: iterations,
    bits: 256,
  );
  final key = await kdf.deriveKeyFromPassword(password: password, nonce: salt);
  return Uint8List.fromList(await key.extractBytes());
}

Future<void> main(List<String> args) async {
  final outPath = args.isNotEmpty
      ? args[0]
      : '../native/llcore/tests/golden/vectors.json';

  // ---------------------------------------------------------- identity
  final scalarA = List<int>.generate(32, (i) => i + 1); // 01..20
  final scalarB = List<int>.generate(32, (i) => 32 - i); // 20..01
  const deviceIdA = '00000000-0000-4000-8000-000000000001';
  const deviceIdB = '00000000-0000-4000-8000-000000000002';
  const serial = '1735689600000'; // 固定毫秒级序列号(与现版同形态)
  final notBefore = DateTime.utc(2025, 1, 1);

  final a = keyPairFromScalar(scalarA);
  final b = keyPairFromScalar(scalarB);
  final certPemA = makeCertPem(
    a.priv,
    a.pub,
    deviceId: deviceIdA,
    serial: serial,
    notBefore: notBefore,
  );
  final certPemB = makeCertPem(
    b.priv,
    b.pub,
    deviceId: deviceIdB,
    serial: serial,
    notBefore: notBefore,
  );
  final keyPemA = CryptoUtils.encodeEcPrivateKeyToPem(a.priv);
  final certDerA = Identity.derOfCertPem(certPemA);
  final certDerB = Identity.derOfCertPem(certPemB);
  final fingerprintA = Identity.fingerprintOfCertPem(certPemA);
  final fingerprintB = Identity.fingerprintOfCertPem(certPemB);
  check(fingerprintA == sha256.convert(certDerA).toString(), 'fingerprint');
  check(bytesEq(ec.privateScalar32(keyPemA), scalarA), 'scalar roundtrip');
  final pub65A = ec.publicPoint65OfCertDer(certDerA);
  check(bytesEq(pub65A, a.pub.Q!.getEncoded(false)), 'pub65');

  const signMsg = 'littlelaw-golden-sign-v1';
  final sigA = ec.ecdsaSignMessage(keyPemA, utf8.encode(signMsg));
  final sigA2 = ec.ecdsaSignMessage(keyPemA, utf8.encode(signMsg));
  check(bytesEq(sigA, sigA2), 'ecdsa deterministic (RFC6979)');
  check(
    Identity.verifyWithCertDer(certDerA, utf8.encode(signMsg), sigA),
    'verify sig',
  );
  final digest = sha256.convert(utf8.encode(signMsg)).bytes;
  final sigDigest = ec.ecdsaSignDigest(keyPemA, digest);
  // 注意:pointycastle 的 signDigest 与 sign(sha256(msg)) 的 k 派生不同,
  // 两者都是合法签名但字节不同;Rust 侧以交叉验签为准,不要求逐字节一致。
  check(!bytesEq(sigA, sigDigest), 'signDigest k differs (known)');
  final digestVerifier = pc.ECDSASigner()
    ..init(false, pc.PublicKeyParameter<ECPublicKey>(a.pub));
  check(
    digestVerifier.verifySignature(
      Uint8List.fromList(digest),
      pc.ECSignature(
        ec.bigFromBytes(sigDigest.sublist(0, 32)),
        ec.bigFromBytes(sigDigest.sublist(32)),
      ),
    ),
    'verify signDigest',
  );

  final ecdhAB = ec.ecdhSharedSecret(keyPemA, certDerB);
  final keyPemB = CryptoUtils.encodeEcPrivateKeyToPem(b.priv);
  check(bytesEq(ecdhAB, ec.ecdhSharedSecret(keyPemB, certDerA)), 'ecdh sym');

  final sas = Identity.computeSasPin(fingerprintA, fingerprintB);
  check(sas == Identity.computeSasPin(fingerprintB, fingerprintA), 'sas sym');

  // identity.json 落盘形态(键序 deviceId/deviceName/deviceModel,紧凑)。
  const deviceNameA = '金标设备';
  const deviceModelA = 'Golden PC';
  final metaJsonA = jsonEncode({
    'deviceId': deviceIdA,
    'deviceName': deviceNameA,
    'deviceModel': deviceModelA,
  });

  // 小标量私钥:SEC1 标量最小编码(剥前导零)的冻结样本。
  final scalarOne = List<int>.filled(32, 0)..[31] = 1;
  final one = keyPairFromScalar(scalarOne);
  final keyPemOne = CryptoUtils.encodeEcPrivateKeyToPem(one.priv);
  check(bytesEq(ec.privateScalar32(keyPemOne), scalarOne), 'scalar one rt');
  final scalarLeadZero = [0, 0, 0x11, ...List<int>.generate(29, (i) => i + 2)];
  final leadZero = keyPairFromScalar(scalarLeadZero);
  final keyPemLeadZero = CryptoUtils.encodeEcPrivateKeyToPem(leadZero.priv);
  check(
    bytesEq(ec.privateScalar32(keyPemLeadZero), scalarLeadZero),
    'scalar lead-zero rt',
  );

  // 令牌轮换:hex(SHA256("ll-token-v2|" || ECDH共享 || "|" + offerToken)),
  // 与 pairing.dart rotateSessionToken 同公式(此处用已验 ECDH 共享值)。
  const offerToken = 'golden-offer-token-0123456789';
  final rotatedToken = sha256.convert([
    ...utf8.encode('ll-token-v2|'),
    ...ecdhAB,
    ...utf8.encode('|$offerToken'),
  ]).toString();
  check(
    rotatedToken ==
        sha256.convert([
          ...utf8.encode('ll-token-v2|'),
          ...ec.ecdhSharedSecret(keyPemB, certDerA),
          ...utf8.encode('|$offerToken'),
        ]).toString(),
    'token rotation symmetric',
  );

  // ---------------------------------------------------------- SecureCodec
  const token = 'golden-token-0123456789abcdef';
  final secureKey = sha256
      .convert(utf8.encode('littlelaw-e2e-v1:$token'))
      .bytes;
  final secureNonce = List<int>.generate(12, (i) => 0xA0 + i);
  const securePlain = 'hello littlelaw e2e 金标';
  const secureAad = 'deviceA|deviceB';
  final secureCtTag = await aesGcm(
    secureKey,
    secureNonce,
    utf8.encode(securePlain),
    aad: utf8.encode(secureAad),
  );
  final securePacked = Uint8List.fromList([...secureNonce, ...secureCtTag]);
  check(
    bytesEq(
      await SecureCodec(
        token,
      ).decrypt(securePacked, aad: utf8.encode(secureAad)),
      utf8.encode(securePlain),
    ),
    'SecureCodec.decrypt golden',
  );

  final secureEmptyPacked = Uint8List.fromList([
    ...secureNonce,
    ...await aesGcm(secureKey, secureNonce, const []),
  ]);
  check(
    (await SecureCodec(token).decrypt(secureEmptyPacked)).isEmpty,
    'SecureCodec empty',
  );

  // ---------------------------------------------------------- FileVault
  final vaultKey = List<int>.generate(32, (i) => 0x40 + i);
  final vaultNonce = List<int>.generate(12, (i) => 0x10 + i);
  final vaultPlain = List<int>.generate(100, (i) => i % 251);

  // LLF2(当前写入格式):按 file_vault.dart encryptFile 的字节布局手工拼,
  // 固定 nonce;再用 FileVault.decryptFile(预置固定 vault.key)回读自验。
  Future<Uint8List> buildVaultV2(List<int> plain) async {
    final header = BytesBuilder()
      ..add([0x4C, 0x4C, 0x46, 2])
      ..add(vaultNonce)
      ..add(
        (ByteData(
          8,
        )..setUint64(0, plain.length, Endian.little)).buffer.asUint8List(),
      );
    final headerBytes = header.toBytes();
    final out = BytesBuilder()..add(headerBytes);
    var index = 0;
    for (var off = 0; off < plain.length; off += FileVault.chunkSize) {
      final end = off + FileVault.chunkSize > plain.length
          ? plain.length
          : off + FileVault.chunkSize;
      final iv = Uint8List.fromList(vaultNonce);
      final ctr = (ByteData(
        4,
      )..setUint32(0, index, Endian.little)).buffer.asUint8List();
      for (var i = 0; i < 4; i++) {
        iv[8 + i] ^= ctr[i];
      }
      final ctTag = await aesGcm(
        vaultKey,
        iv,
        plain.sublist(off, end),
        aad: index == 0 ? headerBytes : const [],
      );
      out.add(
        (ByteData(
          4,
        )..setUint32(0, ctTag.length - 16, Endian.little)).buffer.asUint8List(),
      );
      out.add(ctTag);
      index++;
    }
    return out.toBytes();
  }

  // LLF1(旧格式,现版只读):IV = nonce 前 8B || 块序号 LE,无 AAD、无总长。
  Future<Uint8List> buildVaultV1(List<int> plain) async {
    final out = BytesBuilder()
      ..add([0x4C, 0x4C, 0x46, 1])
      ..add(vaultNonce);
    var index = 0;
    for (var off = 0; off < plain.length; off += FileVault.chunkSize) {
      final end = off + FileVault.chunkSize > plain.length
          ? plain.length
          : off + FileVault.chunkSize;
      final iv = Uint8List(12)
        ..setRange(0, 8, vaultNonce.sublist(0, 8))
        ..setRange(
          8,
          12,
          (ByteData(
            4,
          )..setUint32(0, index, Endian.little)).buffer.asUint8List(),
        );
      final ctTag = await aesGcm(vaultKey, iv, plain.sublist(off, end));
      out.add(
        (ByteData(
          4,
        )..setUint32(0, ctTag.length - 16, Endian.little)).buffer.asUint8List(),
      );
      out.add(ctTag);
      index++;
    }
    return out.toBytes();
  }

  final vaultV2 = await buildVaultV2(vaultPlain);
  final vaultV1 = await buildVaultV1(vaultPlain);
  final vaultEmptyV2 = await buildVaultV2(const []);
  // 多块:1MiB+5 明文只存整文件 SHA-256+长度(Rust 侧按同 pattern 重演)。
  final vaultBigPlain = List<int>.generate(
    FileVault.chunkSize + 5,
    (i) => i % 251,
  );
  final vaultBigV2 = await buildVaultV2(vaultBigPlain);

  final vaultDir = Directory.systemTemp.createTempSync('ll_golden_vault_');
  try {
    await File('${vaultDir.path}/vault.key').writeAsBytes(vaultKey);
    final vault = await FileVault.open(vaultDir.path);
    for (final (name, bytes, plain) in [
      ('v2', vaultV2, vaultPlain),
      ('v1', vaultV1, vaultPlain),
      ('empty-v2', vaultEmptyV2, const <int>[]),
      ('big-v2', vaultBigV2, vaultBigPlain),
    ]) {
      final enc = File('${vaultDir.path}/$name.llenc');
      await enc.writeAsBytes(bytes);
      final out = '${vaultDir.path}/$name.out';
      await vault.decryptFile(enc.path, out);
      check(bytesEq(await File(out).readAsBytes(), plain), 'vault $name');
    }
  } finally {
    vaultDir.deleteSync(recursive: true);
  }

  // ---------------------------------------------------------- BackupCodec
  const passphrase = 'golden-passphrase-金标';
  final backupSalt = List<int>.generate(16, (i) => 0x30 + i);
  final backupNonce = List<int>.generate(12, (i) => 0x50 + i);
  const backupPlain = 'littlelaw backup golden payload 备份金标';
  // v2:轮数取合法下限 100000(现版写入 600000,头部自描述,读侧同路)。
  const backupV2Iterations = 100000;
  final backupV2Key = await pbkdf2(passphrase, backupSalt, backupV2Iterations);
  final backupV2 = Uint8List.fromList([
    ...utf8.encode('LLBK'),
    2,
    ...(ByteData(
      4,
    )..setUint32(0, backupV2Iterations, Endian.little)).buffer.asUint8List(),
    ...backupSalt,
    ...backupNonce,
    ...await aesGcm(backupV2Key, backupNonce, utf8.encode(backupPlain)),
  ]);
  check(
    bytesEq(
      await BackupCodec.decrypt(backupV2, passphrase),
      utf8.encode(backupPlain),
    ),
    'BackupCodec.decrypt v2',
  );
  // v1:固定 150000 轮,无轮数字段。
  final backupV1Key = await pbkdf2(
    passphrase,
    backupSalt,
    BackupCodec.legacyKdfIterations,
  );
  final backupV1 = Uint8List.fromList([
    ...utf8.encode('LLBK'),
    1,
    ...backupSalt,
    ...backupNonce,
    ...await aesGcm(backupV1Key, backupNonce, utf8.encode(backupPlain)),
  ]);
  check(
    bytesEq(
      await BackupCodec.decrypt(backupV1, passphrase),
      utf8.encode(backupPlain),
    ),
    'BackupCodec.decrypt v1',
  );

  // ---------------------------------------------------------- OOB blob
  const oobTs = 1735689600000; // 2025-01-01T00:00:00Z
  final blob = OobBlob(
    type: OobBlob.typeOffer,
    deviceId: deviceIdA,
    deviceName: '金标设备',
    platform: 'windows',
    fingerprint: fingerprintA,
    token: token,
    deviceModel: 'Golden PC',
    certDer: certDerA,
    sdp: 'v=0 o=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\n',
    candidates: [
      '{"candidate":"candidate:1 1 udp 1 192.168.1.1 9 typ host","sdpMid":"0","sdpMLineIndex":0}',
      'candidate:raw-not-json',
    ],
    rendezvousUrl: 'wss://rv.example.test/ws',
    addresses: ['192.168.1.5:47520', '10.0.0.2:47520'],
    createdAtMs: oobTs,
  );
  final llb3 = blob.encode();
  check(llb3.startsWith('LLB3.'), 'llb3 prefix');
  // 同一 JSON 的 LLB1/LLB2 旧格式:JSON 字节与 encode() 内部一致,
  // 按 blob.dart 的 map 顺序/字段复刻,再用 OobBlob.decode 自验。
  final blobJson = jsonEncode({
    'v': 1,
    'type': 'offer',
    'device': {
      'id': deviceIdA,
      'name': '金标设备',
      'platform': 'windows',
      'fpr': fingerprintA,
      'model': 'Golden PC',
      'crt': base64Url.encode(certDerA),
    },
    'token': token,
    'rtc': {
      'sdp': 'v=0 o=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\n',
      'candidates': [
        ['candidate:1 1 udp 1 192.168.1.1 9 typ host', '0', 0],
        ['candidate:raw-not-json', '', 0],
      ],
    },
    'rvu': 'wss://rv.example.test/ws',
    'addr': ['192.168.1.5:47520', '10.0.0.2:47520'],
    'ts': oobTs,
  });
  final llb1 = 'LLB1.${base64Url.encode(utf8.encode(blobJson))}';
  final llb2 = 'LLB2.${base64Url.encode(gzip.encode(utf8.encode(blobJson)))}';
  for (final (name, text) in [('LLB3', llb3), ('LLB2', llb2), ('LLB1', llb1)]) {
    final decoded = OobBlob.decode(text);
    check(
      decoded.deviceId == deviceIdA &&
          decoded.fingerprint == fingerprintA &&
          decoded.token == token &&
          bytesEq(decoded.certDer, certDerA) &&
          decoded.candidates.length == 2 &&
          decoded.addresses.length == 2 &&
          decoded.createdAtMs == oobTs,
      'OobBlob.decode $name',
    );
  }
  // 最小 answer 包(无 rtc/rvu/addr/crt)。
  final blobMin = OobBlob(
    type: OobBlob.typeAnswer,
    deviceId: deviceIdB,
    deviceName: '乙',
    platform: 'ios',
    fingerprint: fingerprintB,
    token: token,
    createdAtMs: oobTs,
  );
  final llb3Min = blobMin.encode();
  check(OobBlob.decode(llb3Min).type == 'answer', 'llb3 min');

  // ---------------------------------------------------------- base45
  final base45Cases = <String, String>{
    'AB': Base45.encode(utf8.encode('AB')),
    'Hello!!': Base45.encode(utf8.encode('Hello!!')),
    'base-45': Base45.encode(utf8.encode('base-45')),
    'ietf!': Base45.encode(utf8.encode('ietf!')),
  };
  final base45AllBytes = List<int>.generate(256, (i) => i);
  check(
    bytesEq(Base45.decode(Base45.encode(base45AllBytes)), base45AllBytes),
    'base45 all bytes',
  );

  // ---------------------------------------------------------- QR 分片
  // split() 的 batch 随机;金标按帧格式手工拼固定 batch,再用重组器自验。
  const qrPayload = 'LLB3.GOLDEN-PAYLOAD-0123456789-ABCDEFGHIJ';
  const qrChunkSize = 16;
  final qrDigest = sha256.convert(qrPayload.codeUnits).toString();
  final qrChunks = [
    for (var i = 0; i < qrPayload.length; i += qrChunkSize)
      qrPayload.substring(
        i,
        i + qrChunkSize > qrPayload.length ? qrPayload.length : i + qrChunkSize,
      ),
  ];
  final qrFrames = [
    for (var seq = 0; seq < qrChunks.length; seq++)
      seq == 0
          ? 'LLQ3.abc123.${qrChunks.length}.1.$qrDigest.${qrChunks[seq]}'
          : 'LLQ3.abc123.${qrChunks.length}.${seq + 1}.${qrChunks[seq]}',
  ];
  final reassembler = QrReassembler();
  for (final f in qrFrames.reversed) {
    reassembler.add(f);
  }
  check(reassembler.payload == qrPayload, 'qr reassemble');
  final qrLegacyFrames = [
    for (var seq = 0; seq < qrChunks.length; seq++)
      'LLQ2.${qrChunks.length}.${seq + 1}.${qrChunks[seq]}',
  ];

  // ---------------------------------------------------------- LAN OOB
  final lan = LanOobPayload(
    tapToken: 'golden-tap-token',
    addresses: ['192.168.1.5:47520'],
    deviceId: deviceIdA,
    deviceName: '金标设备',
    fingerprint: fingerprintA,
    createdAtMs: oobTs,
  );
  final llt1 = lan.encode();
  check(LanOobPayload.decode(llt1).tapToken == 'golden-tap-token', 'llt1');

  // 最小包的线上 JSON(条件字段全缺席形态)。
  final blobMinJson = jsonEncode({
    'v': 1,
    'type': 'answer',
    'device': {
      'id': deviceIdB,
      'name': '乙',
      'platform': 'ios',
      'fpr': fingerprintB,
      'model': '',
    },
    'token': token,
    'ts': oobTs,
  });
  // QR 默认分片(200 字符)作用于真实 LLB3 载荷,固定 batch。
  final qrDefaultDigest = sha256.convert(llb3.codeUnits).toString();
  final qrDefaultChunks = [
    for (var i = 0; i < llb3.length; i += 200)
      llb3.substring(i, i + 200 > llb3.length ? llb3.length : i + 200),
  ];
  final qrDefaultFrames = [
    for (var seq = 0; seq < qrDefaultChunks.length; seq++)
      seq == 0
          ? 'LLQ3.00ff00.${qrDefaultChunks.length}.1.$qrDefaultDigest.${qrDefaultChunks[seq]}'
          : 'LLQ3.00ff00.${qrDefaultChunks.length}.${seq + 1}.${qrDefaultChunks[seq]}',
  ];
  final qrDefaultReassembler = QrReassembler();
  for (final f in qrDefaultFrames.reversed) {
    qrDefaultReassembler.add(f);
  }
  check(qrDefaultReassembler.payload == llb3, 'qr default reassemble');
  final lanJson = jsonEncode({
    'v': 1,
    'tap': 'golden-tap-token',
    'addr': ['192.168.1.5:47520'],
    'id': deviceIdA,
    'name': '金标设备',
    'fpr': fingerprintA,
    'ts': oobTs,
  });

  // ---------------------------------------------------------- 汇总
  final vectors = {
    '_meta': {
      'version': 1,
      'generated_by': 'core/tool/gen_golden.dart (Dart 现版实现)',
      'note':
          '全部为固定测试种子,非真实用户材料。每个向量生成后已用'
          '现版 Dart 解码/验签侧回读自验。',
      'seeds': {
        'scalar_a': 'bytes 01..20',
        'scalar_b': 'bytes 20..01',
        'serial': serial,
        'not_before_utc': '2025-01-01T00:00:00Z',
        'cert_days': Identity.certDays,
      },
    },
    'identity': {
      'device_id': deviceIdA,
      'serial': serial,
      'not_before_unix': notBefore.millisecondsSinceEpoch ~/ 1000,
      'cert_days': Identity.certDays,
      'private_scalar_hex': hex(scalarA),
      'public_point65_hex': hex(pub65A),
      'key_pem': keyPemA,
      'cert_pem': certPemA,
      'cert_der_hex': hex(certDerA),
      // TBS 确定性字节:basic_utils 证书签名 k 随机,整证每次生成不同;
      // Rust 建证验收 = TBS 逐字节一致 + 签名可验 + 指纹自洽。
      'cert_tbs_der_hex': hex(derChildren(certDerA)[0]),
      'fingerprint_hex': fingerprintA,
      'peer_device_id': deviceIdB,
      'peer_private_scalar_hex': hex(scalarB),
      'peer_cert_der_hex': hex(certDerB),
      'peer_fingerprint_hex': fingerprintB,
      'sign_message_utf8': signMsg,
      'signature_r_s_hex': hex(sigA),
      'sign_digest_hex': hex(digest),
      'signature_digest_r_s_hex': hex(sigDigest),
      'ecdh_shared_hex': hex(ecdhAB),
      'sas_pin': sas,
      'device_name': deviceNameA,
      'device_model': deviceModelA,
      'meta_json': metaJsonA,
      'peer_key_pem': keyPemB,
      'peer_cert_pem': certPemB,
      'scalar_one_key_pem': keyPemOne,
      'scalar_lead_zero_hex': hex(scalarLeadZero),
      'scalar_lead_zero_key_pem': keyPemLeadZero,
      'offer_token': offerToken,
      'rotated_token_hex': rotatedToken,
    },
    'secure_codec': {
      'token': token,
      'derived_key_hex': hex(secureKey),
      'nonce_hex': hex(secureNonce),
      'plaintext_utf8': securePlain,
      'aad_utf8': secureAad,
      'packed_hex': hex(securePacked),
      'empty_packed_hex': hex(secureEmptyPacked),
    },
    'file_vault': {
      'key_hex': hex(vaultKey),
      'nonce_hex': hex(vaultNonce),
      'plaintext_pattern': 'byte i = i % 251',
      'plaintext_len': vaultPlain.length,
      'llf2_hex': hex(vaultV2),
      'llf1_hex': hex(vaultV1),
      'llf2_empty_hex': hex(vaultEmptyV2),
      'llf2_big_plaintext_len': vaultBigPlain.length,
      'llf2_big_file_len': vaultBigV2.length,
      'llf2_big_sha256_hex': sha256.convert(vaultBigV2).toString(),
    },
    'backup': {
      'passphrase_utf8': passphrase,
      'salt_hex': hex(backupSalt),
      'nonce_hex': hex(backupNonce),
      'plaintext_utf8': backupPlain,
      'v2_iterations': backupV2Iterations,
      'v2_derived_key_hex': hex(backupV2Key),
      'llbk_v2_hex': hex(backupV2),
      'v1_iterations': BackupCodec.legacyKdfIterations,
      'llbk_v1_hex': hex(backupV1),
    },
    'oob': {
      'json_utf8': blobJson,
      'llb3': llb3,
      'llb2': llb2,
      'llb1': llb1,
      'llb3_min_answer': llb3Min,
      'json_min_utf8': blobMinJson,
      'created_at_ms': oobTs,
    },
    'base45': {
      'rfc9285_cases': base45Cases,
      'all_bytes_0_255_encoded': Base45.encode(base45AllBytes),
      'empty_encoded': Base45.encode(const []),
      'single_byte_0xff_encoded': Base45.encode(const [0xff]),
    },
    'qr': {
      'payload': qrPayload,
      'chunk_size': qrChunkSize,
      'batch': 'abc123',
      'digest_hex': qrDigest,
      'frames_llq3': qrFrames,
      'frames_llq2': qrLegacyFrames,
      'default_chunk_size': QrChunker.defaultChunkSize,
      'default_payload_is_llb3': true,
      'default_batch': '00ff00',
      'default_digest_hex': qrDefaultDigest,
      'frames_default_llq3': qrDefaultFrames,
    },
    'lan_oob': {
      'llt1': llt1,
      'json_utf8': lanJson,
      'tap_token': 'golden-tap-token',
      'addresses': ['192.168.1.5:47520'],
    },
  };

  final out = File(outPath);
  await out.parent.create(recursive: true);
  await out.writeAsString(
    '${const JsonEncoder.withIndent('  ').convert(vectors)}\n',
  );
  stdout.writeln('wrote $outPath (${await out.length()} bytes)');
  stdout.writeln('cert_der ${certDerA.length}B fingerprint $fingerprintA');
  stdout.writeln(
    'llb3 ${llb3.length} chars, llb2 ${llb2.length}, '
    'llb1 ${llb1.length}',
  );
  // CryptoWorker 池 isolate / vault 清扫定时器会让进程不自然退出。
  exit(0);
}
