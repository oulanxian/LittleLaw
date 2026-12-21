//! 回归:重新打开 app 时旧 .llenc 图片/文件显示为加密
//! 文件不能预览。引擎启动若未显式开启保险库,应自动把
//! 旧 .llenc 迁移为明文原名并更新 store filePath;
//! 显式开启保险库时不迁移。

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;

use llcore::crypto::FileVault;
use llcore::engine::{Engine, EngineConfig, EngineEvent};
use llcore::facade_ffi::{llcore_engine_call, llcore_engine_close, llcore_engine_create};
use llcore::json::{self, Value};
use llcore::store::{Message, Store};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "llcore-vault-auto-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 预置旧版本数据目录:vault.key + inbox 图片密文 +
/// store 中 DONE 图片消息指向 .llenc。返回 (密文, 明文)。
fn seed_legacy_vault(dir: &PathBuf) -> (PathBuf, PathBuf) {
    let inbox = dir.join("inbox/peer/images");
    std::fs::create_dir_all(&inbox).unwrap();
    let vault = FileVault::open(dir).unwrap();
    let src = dir.join("src.jpg");
    std::fs::write(&src, b"\xff\xd8fake-jpeg").unwrap();
    let enc = inbox.join("photo.jpg.llenc");
    vault.encrypt_file(&src, &enc).unwrap();
    let store = Store::open(&dir.join("littlelaw.db")).unwrap();
    store
        .insert_message(&Message {
            msg_id: "m1".to_string(),
            conv_id: "conv-1".to_string(),
            sender_id: "peer-1".to_string(),
            kind: Message::KIND_IMAGE,
            file_id: Some("file-1".to_string()),
            file_name: Some("photo.jpg".to_string()),
            file_path: Some(enc.to_string_lossy().into_owned()),
            file_state: Message::FILE_STATE_DONE,
            ..Default::default()
        })
        .unwrap();
    (enc, inbox.join("photo.jpg"))
}

fn engine_config(dir: &PathBuf, encrypt: bool) -> EngineConfig {
    let mut config = EngineConfig::new(dir.clone());
    config.grpc_port = 0;
    config.bind_ip = "127.0.0.1".parse().unwrap();
    config.discovery_enabled = false;
    config.encrypt_files_at_rest = encrypt;
    config
}

#[test]
fn engine_start_auto_migrates_legacy_llenc_when_vault_not_enabled() {
    let dir = temp_dir("engine");
    let (enc, plain) = seed_legacy_vault(&dir);

    let engine = Engine::start(engine_config(&dir, false)).unwrap();
    // 明文原名落盘、密文删除、内容一致。
    assert_eq!(std::fs::read(&plain).unwrap(), b"\xff\xd8fake-jpeg");
    assert!(!enc.exists(), "迁移后密文应删除");
    // store filePath 已更新为明文路径(壳据此预览)。
    let store = Store::open(&dir.join("littlelaw.db")).unwrap();
    let msg = store.get_message("m1").unwrap().unwrap();
    assert_eq!(
        msg.file_path.as_deref(),
        Some(plain.to_string_lossy().as_ref())
    );
    // 自检报告 + 事件。
    let report = engine.vault_migration_report().expect("迁移报告");
    assert_eq!(report.scanned, 1);
    assert_eq!(report.migrated_count(), 1);
    assert_eq!(report.failed_count(), 0);
    let rx = engine.take_event_receiver().unwrap();
    let mut saw_event = false;
    while let Ok(event) = rx.try_recv() {
        if let EngineEvent::VaultAutoMigrated(r) = event {
            assert_eq!(r.migrated_count(), 1);
            saw_event = true;
        }
    }
    assert!(saw_event, "应发出 VaultAutoMigrated 事件");
    engine.shutdown();

    // 重开引擎:已明文,无事可做,不生成序号副本。
    let engine = Engine::start(engine_config(&dir, false)).unwrap();
    let report = engine.vault_migration_report().unwrap();
    assert_eq!(report.scanned, 0);
    assert!(!dir.join("inbox/peer/images/photo.jpg.1").exists());
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn engine_start_keeps_llenc_when_vault_explicitly_enabled() {
    let dir = temp_dir("engine-vault");
    let (enc, plain) = seed_legacy_vault(&dir);
    let engine = Engine::start(engine_config(&dir, true)).unwrap();
    assert!(enc.exists(), "显式开保险库不迁移,密文保留");
    assert!(!plain.exists());
    assert!(engine.vault_migration_report().is_none());
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

fn facade_create(config: &str) -> *mut c_void {
    let mut handle: *mut c_void = ptr::null_mut();
    let code = unsafe { llcore_engine_create(config.as_ptr(), config.len(), &mut handle) };
    assert_eq!(code, 0, "engine create failed: {config}");
    handle
}

fn facade_call(handle: *mut c_void, req: &str) -> Value {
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
    assert_eq!(code, -6, "probe: {req}");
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

#[test]
fn facade_start_auto_migrates_and_reports_in_engine_info() {
    let dir = temp_dir("facade");
    let (enc, plain) = seed_legacy_vault(&dir);
    let handle = facade_create(&format!(
        r#"{{"dataDir":{},"deviceName":"Facade"}}"#,
        Value::str(dir.to_string_lossy()).to_json()
    ));
    assert_eq!(std::fs::read(&plain).unwrap(), b"\xff\xd8fake-jpeg");
    assert!(!enc.exists());
    let info = facade_call(handle, r#"{"method":"engine.info"}"#);
    let migration = info.get("vaultMigration").expect("vaultMigration 字段");
    assert_eq!(
        migration.get("migratedCount").and_then(|x| x.as_i64()),
        Some(1),
        "{}",
        info.to_json()
    );
    assert_eq!(
        migration.get("failedCount").and_then(|x| x.as_i64()),
        Some(0)
    );
    unsafe { llcore_engine_close(handle) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn facade_explicit_use_vault_keeps_llenc() {
    let dir = temp_dir("facade-vault");
    let (enc, plain) = seed_legacy_vault(&dir);
    let handle = facade_create(&format!(
        r#"{{"dataDir":{},"deviceName":"Facade","useVault":true}}"#,
        Value::str(dir.to_string_lossy()).to_json()
    ));
    assert!(enc.exists(), "显式 useVault 不自动迁移");
    assert!(!plain.exists());
    let info = facade_call(handle, r#"{"method":"engine.info"}"#);
    assert_eq!(info.get("vaultMigration"), Some(&Value::Null));
    unsafe { llcore_engine_close(handle) };
    let _ = std::fs::remove_dir_all(&dir);
}
