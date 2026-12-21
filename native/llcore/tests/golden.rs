//! 金标向量测试:用 Dart 现版生成的 vectors.json 冻结兼容面。
//! 生成方式:cd core && dart run tool/gen_golden.dart
//! (固定测试种子,生成时已用 Dart 解码侧回读自验;见脚本头注释。)
//!
//! 断言口径:
//! - Rust 解 Dart 产物:全部金标必须可解/可验;
//! - Rust 产物与 Dart 一致:确定性格式逐字节比对(证书 TBS/PEM 形态、
//!   SecureCodec 固定 nonce、LLF2 固定 nonce、LLBK 固定
//!   参数、LLT1、Base45、QR 固定 batch、ECDSA 消息签名 RFC6979);
//!   证书签名在 Dart 侧为随机 k,按字段级比对 + 验签 + 指纹自洽校验;
//! - LZMA 编码器实现不同,LLB3 不要求逐字节一致,要求互解一致
//!   (Rust 产物头形态 0x5D/8MiB/真实大小与 Dart 相同,见 oob 测试)。

use std::path::PathBuf;

use llcore::crypto::{rotate_session_token, BackupCodec, FileVault, SecureCodec};
use llcore::identity::{self, Identity};
use llcore::json::{self, Value};
use llcore::oob::{self, LanOobPayload, OobBlob, QrReassembler};
use llcore::util::hex_decode;

fn vectors() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/vectors.json");
    let text = std::fs::read_to_string(&path).expect("read golden vectors");
    json::parse(&text).expect("parse golden vectors")
}

fn get<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    let mut cur = v;
    for key in path {
        cur = cur.get(key).unwrap_or_else(|| panic!("missing {key}"));
    }
    cur
}

fn s(v: &Value, path: &[&str]) -> String {
    get(v, path).as_str().expect("string field").to_string()
}

fn hex(v: &Value, path: &[&str]) -> Vec<u8> {
    hex_decode(&s(v, path)).expect("hex field")
}

fn arr32(bytes: &[u8]) -> [u8; 32] {
    bytes.try_into().expect("32 bytes")
}

#[test]
fn identity_certificate_and_fixed_width_key() {
    let v = vectors();
    let scalar = arr32(&hex(&v, &["identity", "private_scalar_hex"]));
    let device_id = s(&v, &["identity", "device_id"]);
    let serial: u64 = s(&v, &["identity", "serial"]).parse().unwrap();
    let not_before = get(&v, &["identity", "not_before_unix"]).as_i64().unwrap();
    let cert_der = hex(&v, &["identity", "cert_der_hex"]);

    // Rust 构建证书:TBS 与 Dart(basic_utils)逐字节一致;签名 Dart 侧
    // 随机 k、Rust 侧 RFC6979,故整 DER 不要求一致,验签+指纹自洽为准。
    let built = identity::build_cert_der(&scalar, &device_id, serial, not_before).unwrap();
    let golden_info = identity::parse_cert_der(&cert_der).unwrap();
    let built_info = identity::parse_cert_der(&built).unwrap();
    assert_eq!(built_info.tbs_der, golden_info.tbs_der, "cert TBS identical");
    assert_eq!(built_info.subject_cn, golden_info.subject_cn);
    assert_eq!(built_info.serial, golden_info.serial);
    assert_eq!(
        llcrypto::p256_verify(
            &built_info.public_point65,
            &built_info.tbs_der,
            &built_info.signature_r_s
        ),
        Ok(true)
    );
    // PEM 形态:金标 PEM 解码回 DER,且 Rust 编码金标 DER 逐字一致。
    assert_eq!(
        identity::cert_pem_encode(&cert_der),
        s(&v, &["identity", "cert_pem"])
    );
    assert_eq!(
        identity::der_of_cert_pem(&s(&v, &["identity", "cert_pem"])).unwrap(),
        cert_der
    );
    assert_eq!(
        identity::key_pem_encode(&scalar).unwrap(),
        s(&v, &["identity", "key_pem"])
    );
    assert_eq!(
        identity::key_pem_parse(&s(&v, &["identity", "key_pem"])).unwrap(),
        scalar
    );
    // 旧的短格式只要求能读取。新建身份与导出的密钥一律为 32 字节。
    let mut one = [0u8; 32];
    one[31] = 1;
    let lead_zero = arr32(&hex(&v, &["identity", "scalar_lead_zero_hex"]));
    for (field, expected) in [
        ("scalar_one_key_pem", one),
        ("scalar_lead_zero_key_pem", lead_zero),
    ] {
        let old = s(&v, &["identity", field]);
        assert_eq!(identity::key_pem_parse(&old).unwrap(), expected);
        let key = identity::key_pem_encode(&expected).unwrap();
        let der = identity::pem_decode(&key).unwrap();
        let fields = identity::Der::parse_full(&der).unwrap().children().unwrap();
        assert_eq!(fields[1].content, &expected[..]);
        assert_eq!(identity::key_pem_parse(&key).unwrap(), expected);
    }

    // 指纹/SAS/解析字段。
    let fingerprint = s(&v, &["identity", "fingerprint_hex"]);
    assert_eq!(identity::fingerprint_of_cert_der(&cert_der), fingerprint);
    assert_eq!(
        identity::fingerprint_of_cert_pem(&s(&v, &["identity", "cert_pem"])).unwrap(),
        fingerprint
    );
    let peer_fingerprint = s(&v, &["identity", "peer_fingerprint_hex"]);
    assert_eq!(
        identity::compute_sas_pin(&fingerprint, &peer_fingerprint),
        s(&v, &["identity", "sas_pin"])
    );
    assert_eq!(
        identity::compute_sas_pin(&peer_fingerprint, &fingerprint),
        s(&v, &["identity", "sas_pin"])
    );
    let info = identity::parse_cert_der(&cert_der).unwrap();
    assert_eq!(info.subject_cn.as_deref(), Some(device_id.as_str()));
    assert_eq!(info.issuer_cn.as_deref(), Some(device_id.as_str()));
    assert_eq!(info.not_before_unix, not_before);
    assert_eq!(
        info.not_after_unix,
        not_before + identity::CERT_DAYS * 86400
    );
    assert_eq!(
        info.public_point65.to_vec(),
        hex(&v, &["identity", "public_point65_hex"])
    );
    // 自签验签(TBS + 签名 r||s)。
    assert_eq!(
        llcrypto::p256_verify(&info.public_point65, &info.tbs_der, &info.signature_r_s),
        Ok(true)
    );

    // 对端证书同样 TBS 逐字节复现。
    let peer_scalar = arr32(&hex(&v, &["identity", "peer_private_scalar_hex"]));
    let peer_built = identity::build_cert_der(
        &peer_scalar,
        &s(&v, &["identity", "peer_device_id"]),
        serial,
        not_before,
    )
    .unwrap();
    assert_eq!(
        identity::parse_cert_der(&peer_built).unwrap().tbs_der,
        identity::parse_cert_der(&hex(&v, &["identity", "peer_cert_der_hex"]))
            .unwrap()
            .tbs_der
    );
    assert_eq!(
        identity::cert_pem_encode(&hex(&v, &["identity", "peer_cert_der_hex"])),
        s(&v, &["identity", "peer_cert_pem"])
    );
    assert_eq!(
        identity::key_pem_parse(&s(&v, &["identity", "peer_key_pem"])).unwrap(),
        peer_scalar
    );
}

#[test]
fn identity_pkcs8_key_parse() {
    let v = vectors();
    let scalar = arr32(&hex(&v, &["identity", "private_scalar_hex"]));
    // 手工拼 PKCS#8:SEQ{0, SEQ{ecPublicKey, prime256v1}, OCTET(SEC1)}。
    let sec1 = identity::sec1_der_encode(&scalar).unwrap();
    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if content.len() < 0x80 {
            out.push(content.len() as u8);
        } else {
            out.push(0x81);
            out.push(content.len() as u8);
        }
        out.extend_from_slice(content);
        out
    }
    let alg = tlv(
        0x30,
        &[
            0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
            0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
        ],
    );
    let mut body = vec![0x02, 0x01, 0x00];
    body.extend_from_slice(&alg);
    body.extend_from_slice(&tlv(0x04, &sec1));
    let pkcs8 = tlv(0x30, &body);
    assert_eq!(identity::key_der_parse(&pkcs8).unwrap(), scalar);
}

#[test]
fn ecdsa_ecdh_and_token_rotation() {
    let v = vectors();
    let scalar = arr32(&hex(&v, &["identity", "private_scalar_hex"]));
    let peer_scalar = arr32(&hex(&v, &["identity", "peer_private_scalar_hex"]));
    let pub65: [u8; 65] = hex(&v, &["identity", "public_point65_hex"])
        .try_into()
        .unwrap();
    let msg = s(&v, &["identity", "sign_message_utf8"]);

    // 消息签名 RFC6979 无 low-S:与 Dart pointycastle 逐字节一致。
    let sig = llcrypto::p256_sign(&scalar, msg.as_bytes()).unwrap();
    assert_eq!(sig.to_vec(), hex(&v, &["identity", "signature_r_s_hex"]));
    assert_eq!(llcrypto::p256_verify(&pub65, msg.as_bytes(), &sig), Ok(true));

    // 摘要签名:Dart signDigest 的 k 派生与 Rust 不同(金标注释),
    // 口径为互验通过,不要求逐字节一致。
    let digest = arr32(&hex(&v, &["identity", "sign_digest_hex"]));
    let dart_sig: [u8; 64] = hex(&v, &["identity", "signature_digest_r_s_hex"])
        .try_into()
        .unwrap();
    assert_eq!(
        llcrypto::p256_verify_digest(&pub65, &digest, &dart_sig),
        Ok(true)
    );
    let rust_sig = llcrypto::p256_sign_digest(&scalar, &digest).unwrap();
    assert_eq!(
        llcrypto::p256_verify_digest(&pub65, &digest, &rust_sig),
        Ok(true)
    );

    // ECDH 对称且与金标一致;令牌轮换公式一致。
    let peer_cert = hex(&v, &["identity", "peer_cert_der_hex"]);
    let peer_pub = identity::public_point65_of_cert_der(&peer_cert).unwrap();
    let shared = llcrypto::p256_ecdh(&scalar, &peer_pub).unwrap();
    assert_eq!(shared.to_vec(), hex(&v, &["identity", "ecdh_shared_hex"]));
    assert_eq!(
        llcrypto::p256_ecdh(&peer_scalar, &pub65).unwrap(),
        shared
    );
    assert_eq!(
        rotate_session_token(&scalar, &peer_cert, &s(&v, &["identity", "offer_token"]))
            .unwrap(),
        s(&v, &["identity", "rotated_token_hex"])
    );
    assert!(rotate_session_token(&scalar, &[], "tok").is_err());
}

#[test]
fn secure_codec_golden() {
    let v = vectors();
    let codec = SecureCodec::new(&s(&v, &["secure_codec", "token"]));
    assert_eq!(
        codec.derived_key().to_vec(),
        hex(&v, &["secure_codec", "derived_key_hex"])
    );
    let packed = hex(&v, &["secure_codec", "packed_hex"]);
    let aad = s(&v, &["secure_codec", "aad_utf8"]);
    let plain = s(&v, &["secure_codec", "plaintext_utf8"]);
    assert_eq!(codec.decrypt(&packed, aad.as_bytes()).unwrap(), plain.as_bytes());
    let nonce: [u8; 12] = hex(&v, &["secure_codec", "nonce_hex"]).try_into().unwrap();
    assert_eq!(
        codec.encrypt_with_nonce(&nonce, plain.as_bytes(), aad.as_bytes()),
        packed
    );
    // 空明文 + 空 AAD。
    let empty_packed = hex(&v, &["secure_codec", "empty_packed_hex"]);
    assert!(codec.decrypt(&empty_packed, &[]).unwrap().is_empty());
    assert_eq!(codec.encrypt_with_nonce(&nonce, &[], &[]), empty_packed);
    // 篡改/AAD 不符必须认证失败。
    let mut tampered = packed.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert!(codec.decrypt(&tampered, aad.as_bytes()).is_err());
    assert!(codec.decrypt(&packed, b"other").is_err());
    // 随机 nonce 往返。
    let rt = codec.encrypt(b"roundtrip", b"ctx").unwrap();
    assert_eq!(codec.decrypt(&rt, b"ctx").unwrap(), b"roundtrip");
}

#[test]
fn file_vault_golden() {
    let v = vectors();
    let key = arr32(&hex(&v, &["file_vault", "key_hex"]));
    let nonce: [u8; 12] = hex(&v, &["file_vault", "nonce_hex"]).try_into().unwrap();
    let plain_len = get(&v, &["file_vault", "plaintext_len"]).as_i64().unwrap() as usize;
    let plain: Vec<u8> = (0..plain_len).map(|i| (i % 251) as u8).collect();
    let vault = FileVault::from_key(key);

    // Rust 解 Dart LLF1/LLF2/空文件;固定 nonce 加密逐字节一致。
    assert_eq!(
        vault.decrypt_bytes(&hex(&v, &["file_vault", "llf2_hex"])).unwrap(),
        plain
    );
    assert_eq!(
        vault.decrypt_bytes(&hex(&v, &["file_vault", "llf1_hex"])).unwrap(),
        plain
    );
    assert!(vault
        .decrypt_bytes(&hex(&v, &["file_vault", "llf2_empty_hex"]))
        .unwrap()
        .is_empty());
    assert_eq!(
        vault.encrypt_bytes_with_nonce(&nonce, &plain),
        hex(&v, &["file_vault", "llf2_hex"])
    );
    assert_eq!(
        vault.encrypt_bytes_with_nonce(&nonce, &[]),
        hex(&v, &["file_vault", "llf2_empty_hex"])
    );

    // 多块(1MiB+5):整文件长度 + SHA-256 与 Dart 产物一致。
    let big_len = get(&v, &["file_vault", "llf2_big_plaintext_len"])
        .as_i64()
        .unwrap() as usize;
    let big_plain: Vec<u8> = (0..big_len).map(|i| (i % 251) as u8).collect();
    let big = vault.encrypt_bytes_with_nonce(&nonce, &big_plain);
    assert_eq!(
        big.len() as i64,
        get(&v, &["file_vault", "llf2_big_file_len"]).as_i64().unwrap()
    );
    assert_eq!(
        llcore::util::hex_encode(&llcrypto::sha256(&big)),
        s(&v, &["file_vault", "llf2_big_sha256_hex"])
    );
    assert_eq!(vault.decrypt_bytes(&big).unwrap(), big_plain);

    // 篡改头(AAD 认证)/截断必须失败。
    let mut tampered = hex(&v, &["file_vault", "llf2_hex"]);
    tampered[20] ^= 1;
    assert!(vault.decrypt_bytes(&tampered).is_err());
    let truncated = &hex(&v, &["file_vault", "llf2_hex"])[..40];
    assert!(vault.decrypt_bytes(truncated).is_err());
}

#[test]
fn backup_golden() {
    let v = vectors();
    let passphrase = s(&v, &["backup", "passphrase_utf8"]);
    let plain = s(&v, &["backup", "plaintext_utf8"]);
    assert_eq!(
        BackupCodec::decrypt(&hex(&v, &["backup", "llbk_v2_hex"]), &passphrase).unwrap(),
        plain.as_bytes()
    );
    assert_eq!(
        BackupCodec::decrypt(&hex(&v, &["backup", "llbk_v1_hex"]), &passphrase).unwrap(),
        plain.as_bytes()
    );
    // 固定参数加密逐字节一致;派生密钥一致。
    let salt: [u8; 16] = hex(&v, &["backup", "salt_hex"]).try_into().unwrap();
    let nonce: [u8; 12] = hex(&v, &["backup", "nonce_hex"]).try_into().unwrap();
    let iterations = get(&v, &["backup", "v2_iterations"]).as_i64().unwrap() as u32;
    assert_eq!(
        llcrypto::pbkdf2_hmac_sha256_32(passphrase.as_bytes(), &salt, iterations).to_vec(),
        hex(&v, &["backup", "v2_derived_key_hex"])
    );
    assert_eq!(
        BackupCodec::encrypt_with_params(plain.as_bytes(), &passphrase, iterations, &salt, &nonce),
        hex(&v, &["backup", "llbk_v2_hex"])
    );
    // 口令错误/轮数越界拒绝。
    assert!(BackupCodec::decrypt(&hex(&v, &["backup", "llbk_v2_hex"]), "wrong").is_err());
    let mut bad_iters = hex(&v, &["backup", "llbk_v2_hex"]);
    bad_iters[5..9].copy_from_slice(&50_000u32.to_le_bytes());
    assert!(BackupCodec::decrypt(&bad_iters, &passphrase).is_err());
    // 当前写入形态:头 37B、轮数 600000。
    let fresh = BackupCodec::encrypt(b"x", "pw").unwrap();
    assert_eq!(&fresh[..5], b"LLBK\x02");
    assert_eq!(
        u32::from_le_bytes(fresh[5..9].try_into().unwrap()),
        llcore::crypto::BACKUP_KDF_ITERATIONS
    );
}

#[test]
fn oob_golden() {
    let v = vectors();
    let ts = get(&v, &["oob", "created_at_ms"]).as_i64().unwrap();
    let now = ts + 60_000;
    let cert_der = hex(&v, &["identity", "cert_der_hex"]);

    for key in ["llb3", "llb2", "llb1"] {
        let blob = OobBlob::decode_at(&s(&v, &["oob", key]), now)
            .unwrap_or_else(|e| panic!("decode {key}: {e}"));
        assert_eq!(blob.blob_type, "offer");
        assert_eq!(blob.device_id, s(&v, &["identity", "device_id"]));
        assert_eq!(blob.device_name, "金标设备");
        assert_eq!(blob.fingerprint, s(&v, &["identity", "fingerprint_hex"]));
        assert_eq!(blob.cert_der, cert_der);
        assert_eq!(blob.token, s(&v, &["secure_codec", "token"]));
        assert_eq!(blob.candidates.len(), 2);
        assert_eq!(blob.addresses.len(), 2);
        assert_eq!(blob.created_at_ms, ts);
        // 线上 JSON 键序/条件字段与 Dart 逐字节一致。
        assert_eq!(blob.to_wire_json().to_json(), s(&v, &["oob", "json_utf8"]));
    }

    // Rust 编码 LLB3:头形态与 Dart 相同,解码互通(不要求字节一致)。
    let blob = OobBlob::decode_at(&s(&v, &["oob", "llb3"]), now).unwrap();
    let encoded = blob.encode().unwrap();
    assert!(encoded.starts_with("LLB3."));
    let alone = oob::base45_decode(&encoded[5..]).unwrap();
    assert_eq!(alone[0], 0x5d, "lzma props");
    assert_eq!(
        u32::from_le_bytes(alone[1..5].try_into().unwrap()),
        8 * 1024 * 1024,
        "lzma dict 8MiB"
    );
    assert_eq!(
        u64::from_le_bytes(alone[5..13].try_into().unwrap()) as usize,
        s(&v, &["oob", "json_utf8"]).len(),
        "lzma unpacked size"
    );
    assert_eq!(OobBlob::decode_at(&encoded, now).unwrap(), blob);
    // 输入带换行可解,空格有意义不剥。
    let with_newlines = format!("{}\n", &s(&v, &["oob", "llb3"]));
    assert!(OobBlob::decode_at(&with_newlines, now).is_ok());

    // 最小 answer 包:条件字段全缺席。
    let min = OobBlob::decode_at(&s(&v, &["oob", "llb3_min_answer"]), now).unwrap();
    assert_eq!(min.blob_type, "answer");
    assert!(min.cert_der.is_empty() && min.sdp.is_none() && min.addresses.is_empty());
    assert_eq!(min.to_wire_json().to_json(), s(&v, &["oob", "json_min_utf8"]));

    // 未来时间戳拒绝。
    assert!(OobBlob::decode_at(&s(&v, &["oob", "llb1"]), ts - 2 * 86_400_000).is_err());
}

#[test]
fn base45_and_lan_golden() {
    let v = vectors();
    let cases = get(&v, &["base45", "rfc9285_cases"]);
    if let Value::Object(pairs) = cases {
        for (plain, encoded) in pairs {
            let encoded = encoded.as_str().unwrap();
            assert_eq!(oob::base45_encode(plain.as_bytes()), encoded);
            assert_eq!(oob::base45_decode(encoded).unwrap(), plain.as_bytes());
        }
    }
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(
        oob::base45_encode(&all),
        s(&v, &["base45", "all_bytes_0_255_encoded"])
    );
    assert_eq!(
        oob::base45_decode(&s(&v, &["base45", "all_bytes_0_255_encoded"])).unwrap(),
        all
    );
    assert_eq!(oob::base45_encode(&[]), s(&v, &["base45", "empty_encoded"]));
    assert_eq!(
        oob::base45_encode(&[0xff]),
        s(&v, &["base45", "single_byte_0xff_encoded"])
    );

    let lan = LanOobPayload::decode(&s(&v, &["lan_oob", "llt1"])).unwrap();
    assert_eq!(lan.tap_token, s(&v, &["lan_oob", "tap_token"]));
    assert_eq!(lan.addresses, vec!["192.168.1.5:47520".to_string()]);
    assert_eq!(lan.encode(), s(&v, &["lan_oob", "llt1"]));
}

#[test]
fn qr_golden() {
    let v = vectors();
    let payload = s(&v, &["qr", "payload"]);
    let frames3: Vec<String> = get(&v, &["qr", "frames_llq3"])
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect();
    // 固定 batch 切分逐帧一致。
    assert_eq!(
        oob::qr_split(&payload, 16, Some("abc123")).unwrap(),
        frames3
    );
    // 逆序重组(LLQ3 带 digest 终检 / LLQ2 兼容)。
    for key in ["frames_llq3", "frames_llq2"] {
        let mut reassembler = QrReassembler::new();
        for frame in get(&v, &["qr", key]).as_array().unwrap().iter().rev() {
            reassembler.add(frame.as_str().unwrap());
        }
        assert_eq!(reassembler.payload().as_deref(), Some(payload.as_str()));
    }
    // 默认 200 分片作用于真实 LLB3。
    let llb3 = s(&v, &["oob", "llb3"]);
    let default_frames: Vec<String> = get(&v, &["qr", "frames_default_llq3"])
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        oob::qr_split(&llb3, oob::QR_DEFAULT_CHUNK_SIZE, Some("00ff00")).unwrap(),
        default_frames
    );
    let first = oob::qr_parse_frame(&default_frames[0]).unwrap();
    assert_eq!(
        first.digest.as_deref(),
        Some(s(&v, &["qr", "default_digest_hex"]).as_str())
    );
    // 篡改一帧载荷 → digest 终检失败产出 None。
    let mut tampered = frames3.clone();
    tampered[1].push('X');
    let mut reassembler = QrReassembler::new();
    for frame in &tampered {
        reassembler.add(frame);
    }
    assert_eq!(reassembler.payload(), None);
}

#[test]
fn identity_files_golden_and_lifecycle() {
    let v = vectors();
    let dir = std::env::temp_dir().join(format!("llcore-golden-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Dart 产物三文件直接落盘,Rust 加载应原样认领。
    std::fs::write(dir.join("identity.crt"), s(&v, &["identity", "cert_pem"])).unwrap();
    std::fs::write(dir.join("identity.key"), s(&v, &["identity", "key_pem"])).unwrap();
    std::fs::write(dir.join("identity.json"), s(&v, &["identity", "meta_json"])).unwrap();
    let loaded = Identity::load_or_create(&dir, None, None).unwrap();
    assert_eq!(loaded.device_id, s(&v, &["identity", "device_id"]));
    assert_eq!(loaded.device_name, s(&v, &["identity", "device_name"]));
    assert_eq!(loaded.device_model, s(&v, &["identity", "device_model"]));
    assert_eq!(loaded.fingerprint, s(&v, &["identity", "fingerprint_hex"]));
    // 身份签名与金标一致。
    let sig = loaded
        .sign_message(s(&v, &["identity", "sign_message_utf8"]).as_bytes())
        .unwrap();
    assert_eq!(sig.to_vec(), hex(&v, &["identity", "signature_r_s_hex"]));

    // meta 丢失 → 从证书 CN 恢复并回写。
    std::fs::remove_file(dir.join("identity.json")).unwrap();
    let recovered = Identity::load_or_create(&dir, None, Some("Golden PC")).unwrap();
    assert_eq!(recovered.device_id, loaded.device_id);
    assert_eq!(recovered.device_name, "已恢复设备");
    assert_eq!(recovered.fingerprint, loaded.fingerprint);
    assert!(dir.join("identity.json").exists());

    // 全新生成:三文件齐、指纹自洽、重载不变、改名落盘。
    let dir2 = dir.join("fresh");
    let created = Identity::load_or_create(&dir2, Some("测试机"), Some("Model X")).unwrap();
    for name in ["identity.crt", "identity.key", "identity.json"] {
        assert!(dir2.join(name).exists(), "{name}");
    }
    assert_eq!(
        created.fingerprint,
        identity::fingerprint_of_cert_pem(&created.cert_pem).unwrap()
    );
    let info = identity::parse_cert_der(&created.cert_der().unwrap()).unwrap();
    assert_eq!(info.subject_cn.as_deref(), Some(created.device_id.as_str()));
    assert_eq!(
        llcrypto::p256_verify(&info.public_point65, &info.tbs_der, &info.signature_r_s),
        Ok(true)
    );
    let mut reloaded = Identity::load_or_create(&dir2, None, None).unwrap();
    assert_eq!(reloaded.fingerprint, created.fingerprint);
    reloaded.rename(&dir2, "新名字").unwrap();
    assert_eq!(
        Identity::load_or_create(&dir2, None, None).unwrap().device_name,
        "新名字"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vault_file_roundtrip_and_key_open() {
    let dir = std::env::temp_dir().join(format!("llcore-vault-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let vault = FileVault::open(&dir).unwrap();
    assert_eq!(std::fs::read(dir.join("vault.key")).unwrap().len(), 32);
    // 重开同一把钥匙。
    let vault2 = FileVault::open(&dir).unwrap();
    let plain: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("a.bin"), &plain).unwrap();
    vault
        .encrypt_file(&dir.join("a.bin"), &dir.join("a.bin.llenc"))
        .unwrap();
    vault2
        .decrypt_file(&dir.join("a.bin.llenc"), &dir.join("a.out"))
        .unwrap();
    assert_eq!(std::fs::read(dir.join("a.out")).unwrap(), plain);
    let _ = std::fs::remove_dir_all(&dir);
}
