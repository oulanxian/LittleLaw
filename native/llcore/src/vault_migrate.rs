//! 旧保险库文件(.llenc)向明文落盘的迁移。
//!
//! 背景:落盘加密改为「仅显式开启」后,旧版本加密落盘的
//! .llenc 文件在 store 里仍以密文路径登记,壳侧直接拿
//! filePath 预览图片/文件必然失败(显示为加密文件)。
//! 因此引擎启动时若未显式开启保险库,自动把旧 .llenc
//! 解密迁移为明文原名并更新 store 元数据,重开 app 即可
//! 预览;显式开启保险库时不迁移(用户明确要密文落盘)。
//!
//! 迁移口径(与 facade `transfer.vaultMigrate` 共用本模块):
//! - 只处理 store 中 FILE_STATE_DONE 且 filePath 以 .llenc
//!   结尾的消息,同一密文路径被多条消息引用时只解密一次、
//!   逐条更新 filePath;
//! - 另扫 `<dataDir>/inbox` 下未被 store 引用的孤儿 .llenc
//!   (旧版本残留/消息已删),解密为明文原名,避免文件页
//!   按目录扫描时仍看到加密文件;
//! - 明文目标已存在时加序号后缀不覆盖(与旧 vaultMigrate
//!   一致);孤儿文件若明文同名兄弟已存在则跳过不删密文
//!   (无法确认兄弟就是它的明文副本,不冒险);
//! - 解密走 FileVault 流式分块 + 临时文件原子 rename,
//!   认证失败不留半包明文;store 更新全部成功后才删密文,
//!   任一步失败保留密文并逐条报告,下次启动可重试;
//! - vault.key 缺失时绝不新建密钥(新建的密钥解不开旧
//!   文件,只会污染数据目录),直接逐条报告失败。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::crypto::FileVault;
use crate::error::{Error, Result};
use crate::store::{Message, Store};
use crate::transfer::VAULT_ENC_EXT;

/// 单个文件迁移成功记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultMigratedFile {
    /// 引用该文件的消息 ID(孤儿文件为空)。
    pub msg_ids: Vec<String>,
    pub from: String,
    pub to: String,
    /// 明文字节数。
    pub bytes: u64,
}

/// 单个文件迁移失败记录(密文保留,下次启动重试)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultMigrationFailure {
    pub msg_ids: Vec<String>,
    pub path: String,
    pub message: String,
}

/// 一次迁移的完整报告,供启动自检日志/事件/engine.info 上报。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultMigrationReport {
    /// 发现的 .llenc 文件数(store 引用去重后 + 孤儿)。
    pub scanned: usize,
    pub migrated: Vec<VaultMigratedFile>,
    pub failed: Vec<VaultMigrationFailure>,
    /// 跳过数(孤儿文件明文同名兄弟已存在等)。
    pub skipped: usize,
}

impl VaultMigrationReport {
    pub fn migrated_count(&self) -> usize {
        self.migrated.len()
    }

    pub fn failed_count(&self) -> usize {
        self.failed.len()
    }

    /// 是否发现过任何旧加密文件(无则启动日志可静默)。
    pub fn has_work(&self) -> bool {
        self.scanned > 0
    }

    /// 一行自检摘要(启动日志/事件用)。
    pub fn summary_line(&self) -> String {
        format!(
            "vault auto-migrate: scanned={} migrated={} failed={} skipped={}",
            self.scanned,
            self.migrated.len(),
            self.failed.len(),
            self.skipped
        )
    }
}

/// .llenc 路径 → 明文原名路径(去后缀);目标已存在时
/// 加序号后缀不覆盖。非 .llenc 后缀时追加 `.decrypted`。
pub fn vault_plain_target(enc_path: &Path) -> PathBuf {
    let text = enc_path.to_string_lossy().into_owned();
    let base = text
        .strip_suffix(VAULT_ENC_EXT)
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{text}.decrypted"));
    let mut candidate = PathBuf::from(&base);
    let mut n = 1;
    while candidate.exists() {
        candidate = PathBuf::from(format!("{base}.{n}"));
        n += 1;
    }
    candidate
}

/// 打开已有保险库:vault.key 必须已存在,缺失直接报错,
/// 不像 FileVault::open 那样新建密钥。
pub fn open_existing_vault(data_dir: &Path) -> Result<FileVault> {
    if !data_dir.join("vault.key").exists() {
        return Err(Error::Format(
            "vault.key missing for encrypted files (cannot decrypt legacy .llenc)",
        ));
    }
    FileVault::open(data_dir)
}

/// 递归收集目录下 .llenc 文件(深度有界,防符号链接环;
/// 只跟随普通文件,不跟随目录符号链接)。
fn collect_llenc(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_llenc(&path, depth + 1, out);
        } else if meta.is_file() && path.to_string_lossy().ends_with(VAULT_ENC_EXT) {
            out.push(path);
        }
    }
}

/// 执行一次旧 .llenc → 明文迁移。永不返回 Err:单文件
/// 失败逐条进报告,启动流程据此打自检日志/发事件,
/// 不因个别坏文件阻塞引擎启动。
///
/// `delete_encrypted`:迁移成功后是否删密文。启动自动
/// 迁移传 true(否则孤儿扫描下次启动会重复解密出序号
/// 副本);手动 vaultMigrate 按调用方参数。
pub fn migrate_legacy_vault_files(
    store: &Store,
    data_dir: &Path,
    delete_encrypted: bool,
) -> VaultMigrationReport {
    let mut report = VaultMigrationReport::default();

    // store 引用:按密文路径分组(同文件多消息只解一次)。
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    let messages = store
        .messages_with_file_state(Message::FILE_STATE_DONE)
        .unwrap_or_default();
    for msg in messages {
        let Some(file_path) = msg.file_path else {
            continue;
        };
        if !file_path.ends_with(VAULT_ENC_EXT) {
            continue;
        }
        match group_index.get(&file_path) {
            Some(&i) => groups[i].1.push(msg.msg_id),
            None => {
                group_index.insert(file_path.clone(), groups.len());
                groups.push((file_path, vec![msg.msg_id]));
            }
        }
    }

    // inbox 孤儿:未被 store 引用的 .llenc。
    let mut orphans: Vec<PathBuf> = Vec::new();
    collect_llenc(&data_dir.join("inbox"), 0, &mut orphans);
    let referenced: Vec<PathBuf> = groups.iter().map(|(p, _)| PathBuf::from(p)).collect();
    orphans.retain(|p| !referenced.contains(p));

    report.scanned = groups.len() + orphans.len();
    if report.scanned == 0 {
        return report;
    }

    // 有旧文件才打开保险库;密钥缺失/损坏时全部逐条失败,
    // 不新建密钥、不动任何文件。
    let vault = match open_existing_vault(data_dir) {
        Ok(vault) => vault,
        Err(e) => {
            for (path, msg_ids) in groups {
                report.failed.push(VaultMigrationFailure {
                    msg_ids,
                    path,
                    message: format!("{e}"),
                });
            }
            for path in orphans {
                report.failed.push(VaultMigrationFailure {
                    msg_ids: Vec::new(),
                    path: path.to_string_lossy().into_owned(),
                    message: format!("{e}"),
                });
            }
            return report;
        }
    };

    for (file_path, msg_ids) in groups {
        migrate_one(
            &vault,
            store,
            Path::new(&file_path),
            msg_ids,
            delete_encrypted,
            false,
            &mut report,
        );
    }
    for path in orphans {
        migrate_one(
            &vault,
            store,
            &path,
            Vec::new(),
            delete_encrypted,
            true,
            &mut report,
        );
    }
    report
}

fn migrate_one(
    vault: &FileVault,
    store: &Store,
    enc_path: &Path,
    msg_ids: Vec<String>,
    delete_encrypted: bool,
    orphan: bool,
    report: &mut VaultMigrationReport,
) {
    let fail = |report: &mut VaultMigrationReport, message: String| {
        report.failed.push(VaultMigrationFailure {
            msg_ids: msg_ids.clone(),
            path: enc_path.to_string_lossy().into_owned(),
            message,
        });
    };
    if !enc_path.exists() {
        fail(report, "encrypted file missing on disk".to_string());
        return;
    }
    // 孤儿文件明文同名兄弟已存在:无法确认兄弟即其明文
    // 副本(可能是同名另一文件),跳过且不删密文,避免
    // 每次启动生成序号副本或误删。
    if orphan {
        let text = enc_path.to_string_lossy().into_owned();
        if let Some(base) = text.strip_suffix(VAULT_ENC_EXT) {
            if Path::new(base).exists() {
                report.skipped += 1;
                return;
            }
        }
    }
    let out_path = vault_plain_target(enc_path);
    if let Err(e) = vault.decrypt_file(enc_path, &out_path) {
        fail(report, format!("{e}"));
        return;
    }
    // store 元数据更新:全部引用消息的 filePath 改明文路径。
    // 任一更新失败则删掉刚解密的明文、保留密文待重试,
    // 不留 store 指向密文而磁盘多一份明文的不一致状态。
    for msg_id in &msg_ids {
        if let Err(e) = store.update_file_state(
            msg_id,
            Message::FILE_STATE_DONE,
            Some(&out_path.to_string_lossy()),
        ) {
            let _ = std::fs::remove_file(&out_path);
            fail(report, format!("update store filePath failed: {e}"));
            return;
        }
    }
    if delete_encrypted {
        if let Err(e) = std::fs::remove_file(enc_path) {
            // 明文与 store 已就绪,密文删除失败不回滚;
            // 记为失败提示残留(store 已不引用它,下次启动
            // 孤儿扫描会因明文兄弟存在而跳过,不会重复解密)。
            report.migrated.push(VaultMigratedFile {
                msg_ids: msg_ids.clone(),
                from: enc_path.to_string_lossy().into_owned(),
                to: out_path.to_string_lossy().into_owned(),
                bytes: std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0),
            });
            fail(
                report,
                format!("migrated but failed to delete encrypted file: {e}"),
            );
            return;
        }
    }
    report.migrated.push(VaultMigratedFile {
        msg_ids,
        from: enc_path.to_string_lossy().into_owned(),
        to: out_path.to_string_lossy().into_owned(),
        bytes: std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "llcore-vault-migrate-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn done_image_msg(msg_id: &str, file_path: &Path) -> Message {
        Message {
            msg_id: msg_id.to_string(),
            conv_id: "conv-1".to_string(),
            sender_id: "peer-1".to_string(),
            kind: Message::KIND_IMAGE,
            file_id: Some(format!("file-{msg_id}")),
            file_name: Some("photo.jpg".to_string()),
            file_path: Some(file_path.to_string_lossy().into_owned()),
            file_state: Message::FILE_STATE_DONE,
            ..Default::default()
        }
    }

    #[test]
    fn migrates_store_referenced_and_orphan_llenc() {
        let dir = temp_dir("basic");
        let inbox = dir.join("inbox/peer/images");
        std::fs::create_dir_all(&inbox).unwrap();
        let vault = FileVault::open(&dir).unwrap();
        // store 引用的图片密文。
        let plain_src = dir.join("src.jpg");
        std::fs::write(&plain_src, b"\xff\xd8jpeg-bytes").unwrap();
        let enc = inbox.join("photo.jpg.llenc");
        vault.encrypt_file(&plain_src, &enc).unwrap();
        // 同一密文被两条消息引用(转发副本)。
        // inbox 孤儿密文(store 无引用)。
        let orphan_enc = inbox.join("orphan.png.llenc");
        vault.encrypt_file(&plain_src, &orphan_enc).unwrap();

        let store = Store::open(&dir.join("littlelaw.db")).unwrap();
        store.insert_message(&done_image_msg("m1", &enc)).unwrap();
        store.insert_message(&done_image_msg("m2", &enc)).unwrap();

        let report = migrate_legacy_vault_files(&store, &dir, true);
        assert_eq!(report.scanned, 2, "{}", report.summary_line());
        assert_eq!(report.migrated_count(), 2);
        assert_eq!(report.failed_count(), 0, "{:?}", report.failed);
        // 明文原名落盘、内容一致、密文已删。
        let plain = inbox.join("photo.jpg");
        assert_eq!(std::fs::read(&plain).unwrap(), b"\xff\xd8jpeg-bytes");
        assert!(!enc.exists());
        assert_eq!(
            std::fs::read(inbox.join("orphan.png")).unwrap(),
            b"\xff\xd8jpeg-bytes"
        );
        assert!(!orphan_enc.exists());
        // 两条消息的 filePath 都更新为明文路径。
        for msg_id in ["m1", "m2"] {
            let msg = store.get_message(msg_id).unwrap().unwrap();
            assert_eq!(
                msg.file_path.as_deref(),
                Some(plain.to_string_lossy().as_ref())
            );
            assert_eq!(msg.file_state, Message::FILE_STATE_DONE);
        }
        // 幂等:再跑一次无事可做,不生成序号副本。
        let again = migrate_legacy_vault_files(&store, &dir, true);
        assert_eq!(again.scanned, 0);
        assert!(!inbox.join("photo.jpg.1").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_vault_key_fails_without_creating_key_or_touching_files() {
        let dir = temp_dir("nokey");
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let enc = inbox.join("photo.jpg.llenc");
        std::fs::write(&enc, b"not-really-encrypted").unwrap();
        let store = Store::open(&dir.join("littlelaw.db")).unwrap();
        store.insert_message(&done_image_msg("m1", &enc)).unwrap();

        let report = migrate_legacy_vault_files(&store, &dir, true);
        assert_eq!(report.scanned, 1);
        assert_eq!(report.migrated_count(), 0);
        assert_eq!(report.failed_count(), 1);
        assert!(
            report.failed[0].message.contains("vault.key missing"),
            "{}",
            report.failed[0].message
        );
        // 不新建密钥、不删密文、不改 store。
        assert!(!dir.join("vault.key").exists());
        assert!(enc.exists());
        let msg = store.get_message("m1").unwrap().unwrap();
        assert!(msg.file_path.unwrap().ends_with(".llenc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_llenc_kept_and_reported_plain_sibling_orphan_skipped() {
        let dir = temp_dir("corrupt");
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let _vault = FileVault::open(&dir).unwrap();
        // 损坏的 store 引用密文。
        let enc = inbox.join("bad.jpg.llenc");
        std::fs::write(&enc, b"LLF\x02garbage").unwrap();
        // 孤儿密文但明文同名兄弟已存在 → 跳过。
        let orphan_enc = inbox.join("kept.png.llenc");
        std::fs::write(&orphan_enc, b"whatever").unwrap();
        std::fs::write(inbox.join("kept.png"), b"existing-plain").unwrap();
        let store = Store::open(&dir.join("littlelaw.db")).unwrap();
        store.insert_message(&done_image_msg("m1", &enc)).unwrap();

        let report = migrate_legacy_vault_files(&store, &dir, true);
        assert_eq!(report.scanned, 2);
        assert_eq!(report.migrated_count(), 0);
        assert_eq!(report.failed_count(), 1);
        assert_eq!(report.skipped, 1);
        assert!(enc.exists(), "解密失败保留密文");
        assert!(!inbox.join("bad.jpg").exists(), "不留半包明文");
        assert!(orphan_enc.exists());
        assert_eq!(
            std::fs::read(inbox.join("kept.png")).unwrap(),
            b"existing-plain"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
