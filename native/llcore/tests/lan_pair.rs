//! 局域网扫码配对集成测试:LLT1 码编解码/分类/地址解析 +
//! 双 Engine 直连配对(不经中转、无安全码确认)+ facade
//! transport 两句柄 make/acceptLanPairCode 全流程。
//! 与远程码(LLB offer/answer)分流靠 classify_pair_code。

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use llcore::engine::{Engine, EngineConfig};
use llcore::facade_ffi::{llcore_engine_call, llcore_engine_close, llcore_engine_create};
use llcore::json::{self, Value};
use llcore::oob::{classify_pair_code, parse_lan_address, LanOobPayload, PairCodeKind};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "llcore-lan-pair-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_for(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("wait_for timeout: {what}");
}

fn base_config(dir: &PathBuf, name: &str) -> EngineConfig {
    let mut config = EngineConfig::new(dir.clone());
    config.grpc_port = 0; // 系统分配,码内端口以实际值为准
    config.bind_ip = "127.0.0.1".parse().unwrap();
    config.device_name = Some(name.into());
    config.discovery_enabled = false; // 证明不靠发现/中转,纯码内地址直连
    config.heartbeat_interval_ms = 2_000;
    config
}

#[test]
fn lan_code_codec_classify_and_address_parse() {
    let payload = LanOobPayload {
        tap_token: "tap-token-abc".into(),
        addresses: vec![
            "192.168.1.5:47520".into(),
            "10.0.0.2:47520".into(),
            "192.168.1.5:47520".into(), // 重复候选去重
            "坏地址".into(),            // 不合规候选跳过不整码失败
            "[fd00::1]:47520".into(),
        ],
        device_id: "device-1".into(),
        device_name: "局域网设备".into(),
        fingerprint: "a".repeat(64),
        created_at_ms: 1_735_689_600_000,
    };
    let code = payload.encode();
    assert!(code.starts_with("LLT1."), "局域网码前缀: {code}");
    assert_eq!(classify_pair_code(&code), Some(PairCodeKind::Lan));
    assert_eq!(classify_pair_code("LLB3.xxxx"), Some(PairCodeKind::Remote));
    assert_eq!(classify_pair_code("LLB1.xxxx"), Some(PairCodeKind::Remote));
    assert_eq!(classify_pair_code("LLQ3.abc.2.1.xx"), None, "分片先重组");
    assert_eq!(classify_pair_code("https://example.com"), None);

    let decoded = LanOobPayload::decode(&code).unwrap();
    assert_eq!(decoded.tap_token, payload.tap_token);
    assert_eq!(decoded.fingerprint, payload.fingerprint);
    assert_eq!(decoded.device_id, "device-1");
    assert_eq!(
        decoded.endpoints(),
        vec![
            ("192.168.1.5".to_string(), 47520),
            ("10.0.0.2".to_string(), 47520),
            ("fd00::1".to_string(), 47520),
        ]
    );
    assert_eq!(
        parse_lan_address("192.168.1.5:47520"),
        Some(("192.168.1.5".to_string(), 47520))
    );
    assert_eq!(parse_lan_address("192.168.1.5"), None);
    assert_eq!(parse_lan_address("192.168.1.5:0"), None);
    assert_eq!(parse_lan_address("192.168.1.5:99999"), None);
    assert_eq!(parse_lan_address(":47520"), None);
    // 指纹缺失/损坏的码必须拒绝(pin 依据,不能裸奔)。
    let mut bad = payload.clone();
    bad.fingerprint = "xyz".into();
    assert!(LanOobPayload::decode(&bad.encode()).is_err());
}

#[test]
fn lan_code_direct_pair_both_sides_and_one_time() {
    let dir_a = temp_dir("a");
    let dir_b = temp_dir("b");
    let a = Arc::new(Engine::start(base_config(&dir_a, "扫码方A")).unwrap());
    let b = Arc::new(Engine::start(base_config(&dir_b, "展示方B")).unwrap());
    let (id_a, id_b) = (a.device_id(), b.device_id());

    // B 展示局域网码(测试注入回环地址;真机壳传局域网 IP,
    // 缺省内核枚举并补实际端口,正式部署即 47520)。
    let made = b
        .make_lan_pair_code(Some(&[format!("127.0.0.1:{}", b.grpc_port())]))
        .unwrap();
    assert!(made.code.starts_with("LLT1."));
    assert_eq!(made.addresses, vec![format!("127.0.0.1:{}", b.grpc_port())]);
    let decoded = LanOobPayload::decode(&made.code).unwrap();
    assert_eq!(decoded.device_id, id_b);
    assert_eq!(decoded.fingerprint, b.identity().fingerprint);
    assert!(!decoded.tap_token.is_empty());

    // A 扫码直连配对:无 PIN 确认、无中转,双端入账。
    let result = a.accept_lan_pair_code(&made.code).unwrap();
    assert!(result.accepted, "局域网码配对: {}", result.message);
    assert_eq!(
        result.peer_info.as_ref().map(|p| p.device_id.as_str()),
        Some(id_b.as_str())
    );
    assert!(a.peer_by_id(&id_b).is_some(), "A 侧入账");
    wait_for("B 侧入账", Duration::from_secs(5), || {
        b.peer_by_id(&id_a).is_some()
    });
    // 双端长期令牌一致(ECDH 轮换口径)。
    assert_eq!(
        a.peer_by_id(&id_b).unwrap().token,
        b.peer_by_id(&id_a).unwrap().token
    );
    wait_for("直连在线", Duration::from_secs(10), || {
        a.is_online(&id_b) && b.is_online(&id_a)
    });

    // 一次性:同一张码再扫必须失败(令牌已消费)。
    let reuse = a.accept_lan_pair_code(&made.code);
    assert!(reuse.is_err(), "一次性令牌复用应失败: {reuse:?}");

    // 撤销:新码生成后撤销,扫码失败且原因可读。
    let made2 = b
        .make_lan_pair_code(Some(&[format!("127.0.0.1:{}", b.grpc_port())]))
        .unwrap();
    b.revoke_lan_pair_code();
    let revoked = a.accept_lan_pair_code(&made2.code);
    assert!(revoked.is_err(), "撤销后应失败: {revoked:?}");

    // 过期码:时间戳超 2 分钟窗口快速失败,不拨号。
    let mut expired = LanOobPayload::decode(&made2.code).unwrap();
    expired.created_at_ms -= 10 * 60_000;
    let err = a.accept_lan_pair_code(&expired.encode()).unwrap_err();
    assert!(format!("{err}").contains("过期"), "过期原因: {err}");

    // 指纹被篡改:TLS pin 不符,不得配对成功。
    let made3 = b
        .make_lan_pair_code(Some(&[format!("127.0.0.1:{}", b.grpc_port())]))
        .unwrap();
    let mut tampered = LanOobPayload::decode(&made3.code).unwrap();
    tampered.fingerprint = "b".repeat(64);
    assert!(
        a.accept_lan_pair_code(&tampered.encode()).is_err(),
        "指纹篡改应被 pin 拦截"
    );

    // 不可达地址:聚合报错带地址与改扫远程码提示。
    let made4 = b
        .make_lan_pair_code(Some(&["127.0.0.1:1".to_string()]))
        .unwrap();
    let err = a.accept_lan_pair_code(&made4.code).unwrap_err();
    let text = format!("{err}");
    assert!(text.contains("不可达") && text.contains("远程"), "{text}");

    a.shutdown();
    b.shutdown();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

// ------------------------------------------------------------ facade

fn create(config: &str) -> *mut c_void {
    let mut handle: *mut c_void = ptr::null_mut();
    let code = unsafe { llcore_engine_create(config.as_ptr(), config.len(), &mut handle) };
    assert_eq!(code, 0, "engine create failed: {config}");
    handle
}

fn call(handle: *mut c_void, req: &str) -> Value {
    let mut out_len = 0usize;
    let code = unsafe {
        llcore_engine_call(
            handle,
            req.as_ptr(),
            req.len(),
            ptr::null_mut(),
            0,
            &mut out_len,
        )
    };
    assert_eq!(code, -6, "probe should ask for buffer: {req}");
    let mut buf = vec![0u8; out_len];
    let mut len2 = 0usize;
    let code = unsafe {
        llcore_engine_call(
            handle,
            req.as_ptr(),
            req.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len2,
        )
    };
    assert_eq!(code, 0, "call failed: {req}");
    json::parse(std::str::from_utf8(&buf[..len2]).unwrap()).unwrap()
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or_else(|| panic!("missing string field {key} in {}", v.to_json()))
}

#[test]
fn facade_lan_pair_code_roundtrip() {
    let dir_a = temp_dir("fa");
    let dir_b = temp_dir("fb");
    let cfg = |dir: &PathBuf, name: &str| {
        format!(
            r#"{{"dataDir":{},"deviceName":"{}","useVault":false,"transport":{{"enabled":true,"grpcPort":0,"bindIp":"127.0.0.1","discoveryEnabled":false}}}}"#,
            Value::str(dir.to_string_lossy()).to_json(),
            name
        )
    };
    let ha = create(&cfg(&dir_a, "FacadeA"));
    let hb = create(&cfg(&dir_b, "FacadeB"));
    let info_b = call(hb, r#"{"method":"engine.info"}"#);
    let port_b = info_b.get("grpcPort").and_then(|x| x.as_i64()).unwrap();
    assert!(port_b > 0);

    // 本机地址入口:端口与实际监听一致,候选均为 IP:端口
    // (沙箱可能无局域网 IP,只断言形状不断言非空)。
    let local = call(hb, r#"{"method":"pairing.localAddresses"}"#);
    assert_eq!(local.get("grpcPort").and_then(|x| x.as_i64()), Some(port_b));
    for addr in local
        .get("addresses")
        .and_then(|x| x.as_array())
        .expect("addresses array")
    {
        let text = addr.as_str().expect("address string");
        assert!(text.ends_with(&format!(":{port_b}")), "{text}");
        assert!(parse_lan_address(text).is_some(), "{text}");
    }

    // B 生成局域网码(壳传地址候选)。
    let made = call(
        hb,
        &format!(r#"{{"method":"pairing.makeLanPairCode","addresses":["127.0.0.1:{port_b}"]}}"#),
    );
    assert_eq!(s(&made, "kind"), "lan");
    let code = s(&made, "code").to_string();
    assert!(code.starts_with("LLT1."), "{code}");
    assert_eq!(made.get("ttlSec").and_then(|x| x.as_i64()), Some(120));

    // 分类:局域网码 vs 远程码自动识别。
    let kind = call(
        ha,
        &format!(r#"{{"method":"pairing.classifyPairCode","code":"{code}"}}"#),
    );
    assert_eq!(s(&kind, "kind"), "lan");
    let kind = call(
        ha,
        r#"{"method":"pairing.classifyPairCode","code":"LLB3.xxxx"}"#,
    );
    assert_eq!(s(&kind, "kind"), "remote");

    // A 扫码接受:直连配对成功,peerId 为 B。
    let accepted = call(
        ha,
        &format!(r#"{{"method":"pairing.acceptLanPairCode","code":"{code}"}}"#),
    );
    assert_eq!(
        accepted.get("accepted"),
        Some(&Value::Bool(true)),
        "{}",
        accepted.to_json()
    );
    assert_eq!(s(&accepted, "peerId"), s(&info_b, "deviceId"));

    unsafe {
        llcore_engine_close(ha);
        llcore_engine_close(hb);
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}
