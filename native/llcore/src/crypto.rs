//! 上层加密通路:SecureCodec / FileVault / 备份 LLBK / 令牌轮换。
//! 字节格式与 Dart 现版逐字节兼容(金标向量冻结),原语复用 llcrypto。

use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use crate::error::{Error, Result};
use crate::identity;
use crate::util::hex_encode;

// ------------------------------------------------------------ SecureCodec

/// 应用层端到端加密: key = SHA256("littlelaw-e2e-v1:" + token 文本),
/// AES-256-GCM,输出 nonce(12B) || ciphertext || tag(16B)。
/// AAD 由调用方给(绑定方向/双方/上下文)。
#[derive(Clone)]
pub struct SecureCodec {
    key: [u8; 32],
}

impl SecureCodec {
    pub fn new(token: &str) -> SecureCodec {
        let mut input = Vec::with_capacity(17 + token.len());
        input.extend_from_slice(b"littlelaw-e2e-v1:");
        input.extend_from_slice(token.as_bytes());
        SecureCodec {
            key: llcrypto::sha256(&input),
        }
    }

    pub fn derived_key(&self) -> [u8; 32] {
        self.key
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 12];
        if !llcrypto::random_bytes(&mut nonce) {
            return Err(Error::Io("random source failed".into()));
        }
        Ok(self.encrypt_with_nonce(&nonce, plaintext, aad))
    }

    pub fn encrypt_with_nonce(
        &self,
        nonce: &[u8; 12],
        plaintext: &[u8],
        aad: &[u8],
    ) -> Vec<u8> {
        let ct_tag = llcrypto::aes256_gcm_encrypt(&self.key, nonce, aad, plaintext);
        let mut out = Vec::with_capacity(12 + ct_tag.len());
        out.extend_from_slice(nonce);
        out.extend_from_slice(&ct_tag);
        out
    }

    pub fn decrypt(&self, packed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        if packed.len() < 12 + 16 {
            return Err(Error::Format("ciphertext too short"));
        }
        let nonce: [u8; 12] = packed[..12].try_into().unwrap();
        llcrypto::aes256_gcm_decrypt(&self.key, &nonce, aad, &packed[12..])
            .ok_or(Error::Auth)
    }
}

// ------------------------------------------------------------ FileVault

/// 文件落盘加密。写入恒 v2,读取兼容 v1:
/// - 头 "LLF" + 版本字节;v2 头 24B(魔数4 + nonce12 + 明文长 u64LE),
///   v1 头 16B(魔数4 + nonce12,无总长);
/// - 分块:ct_len u32LE || ct || tag16,块明文上限 1MiB;
/// - v2 块 i 的 IV = nonce 末 4 字节 XOR LE32(i),块 0 的 AAD = 24B
///   完整头、其余块 AAD 空;v1 的 IV = nonce[0..8] || LE32(i),AAD 恒空。
/// 主密钥 vault.key 为裸 32B。
pub struct FileVault {
    key: [u8; 32],
}

pub const VAULT_CHUNK_SIZE: usize = 1024 * 1024;

impl FileVault {
    pub fn from_key(key: [u8; 32]) -> FileVault {
        FileVault { key }
    }

    /// 打开数据目录保险库:vault.key 存在则读(须恰 32B),否则生成落盘。
    /// (Dart 版还管理 vault-cache 解密缓存目录,属上层策略,不在此层。)
    pub fn open(data_dir: &Path) -> Result<FileVault> {
        let key_file = data_dir.join("vault.key");
        if key_file.exists() {
            let key = fs::read(&key_file)?;
            let key: [u8; 32] = key
                .try_into()
                .map_err(|_| Error::Format("vault.key corrupted"))?;
            Ok(FileVault { key })
        } else {
            fs::create_dir_all(data_dir)?;
            let mut key = [0u8; 32];
            if !llcrypto::random_bytes(&mut key) {
                return Err(Error::Io("random source failed".into()));
            }
            fs::write(&key_file, key)?;
            Ok(FileVault { key })
        }
    }

    fn chunk_iv(nonce: &[u8; 12], index: u32, v1: bool) -> [u8; 12] {
        let mut iv = [0u8; 12];
        if v1 {
            iv[..8].copy_from_slice(&nonce[..8]);
            iv[8..].copy_from_slice(&index.to_le_bytes());
        } else {
            iv.copy_from_slice(nonce);
            let ctr = index.to_le_bytes();
            for i in 0..4 {
                iv[8 + i] ^= ctr[i];
            }
        }
        iv
    }

    pub fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 12];
        if !llcrypto::random_bytes(&mut nonce) {
            return Err(Error::Io("random source failed".into()));
        }
        Ok(self.encrypt_bytes_with_nonce(&nonce, plaintext))
    }

    pub fn encrypt_bytes_with_nonce(&self, nonce: &[u8; 12], plaintext: &[u8]) -> Vec<u8> {
        let mut header = Vec::with_capacity(24);
        header.extend_from_slice(b"LLF");
        header.push(2);
        header.extend_from_slice(nonce);
        header.extend_from_slice(&(plaintext.len() as u64).to_le_bytes());
        let mut out = Vec::with_capacity(header.len() + plaintext.len() + 64);
        out.extend_from_slice(&header);
        for (index, chunk) in plaintext.chunks(VAULT_CHUNK_SIZE).enumerate() {
            let aad: &[u8] = if index == 0 { &header } else { &[] };
            let ct_tag = llcrypto::aes256_gcm_encrypt(
                &self.key,
                &Self::chunk_iv(nonce, index as u32, false),
                aad,
                chunk,
            );
            out.extend_from_slice(&((ct_tag.len() - 16) as u32).to_le_bytes());
            out.extend_from_slice(&ct_tag);
        }
        out
    }

    pub fn decrypt_bytes(&self, packed: &[u8]) -> Result<Vec<u8>> {
        let (version, nonce, expected_total, header) = parse_vault_header(packed)?;
        let mut pos = header.len();
        let mut out = Vec::with_capacity(
            expected_total
                .map(|n| n.min(packed.len() as u64) as usize)
                .unwrap_or(0),
        );
        let mut index: u32 = 0;
        while pos < packed.len() {
            if packed.len() - pos < 4 {
                return Err(Error::Format("truncated vault file"));
            }
            let len = u32::from_le_bytes(packed[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            if len > VAULT_CHUNK_SIZE {
                return Err(Error::Format("chunk too large (corrupt?)"));
            }
            if packed.len() - pos < len + 16 {
                return Err(Error::Format("truncated vault file"));
            }
            let aad: &[u8] = if index == 0 && version == 2 {
                header
            } else {
                &[]
            };
            let plain = llcrypto::aes256_gcm_decrypt(
                &self.key,
                &Self::chunk_iv(&nonce, index, version == 1),
                aad,
                &packed[pos..pos + len + 16],
            )
            .ok_or(Error::Auth)?;
            out.extend_from_slice(&plain);
            pos += len + 16;
            index += 1;
        }
        if let Some(total) = expected_total {
            if out.len() as u64 != total {
                return Err(Error::Format("vault file truncated (length mismatch)"));
            }
        }
        Ok(out)
    }

    /// 文件→文件加密(v2,1MiB 分块流式,不整文件入内存)。
    /// 原子写:先写同目录临时文件再 rename,崩溃不留半包密文。
    pub fn encrypt_file(&self, plain_path: &Path, out_path: &Path) -> Result<()> {
        let mut nonce = [0u8; 12];
        if !llcrypto::random_bytes(&mut nonce) {
            return Err(Error::Io("random source failed".into()));
        }
        let total = fs::metadata(plain_path)?.len();
        let mut header = Vec::with_capacity(24);
        header.extend_from_slice(b"LLF");
        header.push(2);
        header.extend_from_slice(&nonce);
        header.extend_from_slice(&total.to_le_bytes());

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = tmp_sibling(out_path);
        let result = (|| -> Result<()> {
            let mut src = BufReader::with_capacity(256 * 1024, fs::File::open(plain_path)?);
            let mut dst = BufWriter::with_capacity(256 * 1024, fs::File::create(&tmp)?);
            dst.write_all(&header)?;
            // 1MiB 分块有界并行加密(背压见 run_chunk_pipeline)。
            let jobs = std::iter::from_fn(move || {
                let mut buf = vec![0u8; VAULT_CHUNK_SIZE];
                match read_full(&mut src, &mut buf) {
                    Ok(0) => None,
                    Ok(n) => {
                        buf.truncate(n);
                        Some(Ok(buf))
                    }
                    Err(e) => Some(Err(e)),
                }
            });
            let header_ref = &header;
            run_chunk_pipeline(
                jobs,
                &|index, chunk: Vec<u8>| {
                    let aad: &[u8] = if index == 0 { header_ref } else { &[] };
                    Ok(llcrypto::aes256_gcm_encrypt(
                        &self.key,
                        &Self::chunk_iv(&nonce, index, false),
                        aad,
                        &chunk,
                    ))
                },
                |_index, ct_tag: Vec<u8>| {
                    dst.write_all(&((ct_tag.len() - 16) as u32).to_le_bytes())?;
                    dst.write_all(&ct_tag)?;
                    Ok(())
                },
            )?;
            dst.flush()?;
            dst.get_ref().sync_all()?;
            Ok(())
        })();
        finish_tmp(result, &tmp, out_path)
    }

    /// 文件→文件解密(兼容 v1/v2,流式)。失败不留半包明文:
    /// 先写临时文件,全部校验通过才 rename 到目标。
    pub fn decrypt_file(&self, enc_path: &Path, out_path: &Path) -> Result<()> {
        let mut src = BufReader::with_capacity(256 * 1024, fs::File::open(enc_path)?);
        let mut head = [0u8; 24];
        let head_len = read_full(&mut src, &mut head)?;
        let (version, nonce, expected_total, header_len) = {
            let (v, n, t, h) = parse_vault_header(&head[..head_len])?;
            (v, n, t, h.len())
        };
        let header = head[..header_len].to_vec();
        // 头后多读的字节(v1 头 16B 时多读了 8B)是分块数据,回填流。
        let mut stream = std::io::Cursor::new(head[header_len..head_len].to_vec()).chain(src);

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = tmp_sibling(out_path);
        let result = (|| -> Result<()> {
            let mut dst = BufWriter::with_capacity(256 * 1024, fs::File::create(&tmp)?);
            let mut produced: u64 = 0;
            // 1MiB 分块有界并行解密;明文先落 tmp,全部块
            // 认证通过才 rename,失败不留半包明文。
            let jobs = std::iter::from_fn(move || {
                let mut len_bytes = [0u8; 4];
                match read_full(&mut stream, &mut len_bytes) {
                    Ok(0) => None,
                    Ok(n) if n < 4 => {
                        Some(Err(Error::Format("truncated vault file")))
                    }
                    Ok(_) => {
                        let len = u32::from_le_bytes(len_bytes) as usize;
                        if len > VAULT_CHUNK_SIZE {
                            return Some(Err(Error::Format(
                                "chunk too large (corrupt?)",
                            )));
                        }
                        let mut ct_tag = vec![0u8; len + 16];
                        match read_full(&mut stream, &mut ct_tag) {
                            Ok(n) if n < len + 16 => {
                                Some(Err(Error::Format("truncated vault file")))
                            }
                            Ok(_) => Some(Ok(ct_tag)),
                            Err(e) => Some(Err(e)),
                        }
                    }
                    Err(e) => Some(Err(e)),
                }
            });
            let header_ref = &header;
            run_chunk_pipeline(
                jobs,
                &|index, ct_tag: Vec<u8>| {
                    let aad: &[u8] = if index == 0 && version == 2 {
                        header_ref
                    } else {
                        &[]
                    };
                    llcrypto::aes256_gcm_decrypt(
                        &self.key,
                        &Self::chunk_iv(&nonce, index, version == 1),
                        aad,
                        &ct_tag,
                    )
                    .ok_or(Error::Auth)
                },
                |_index, plain: Vec<u8>| {
                    dst.write_all(&plain)?;
                    produced += plain.len() as u64;
                    Ok(())
                },
            )?;
            if let Some(total) = expected_total {
                if produced != total {
                    return Err(Error::Format("vault file truncated (length mismatch)"));
                }
            }
            dst.flush()?;
            dst.get_ref().sync_all()?;
            Ok(())
        })();
        finish_tmp(result, &tmp, out_path)
    }
}

/// 有界并行分块流水线:reader 线程顺序读块 → N 个 worker
/// 并行加/解密(块 IV 按序号独立,天然可并行)→ 主线程按
/// 序号有序写出。双向 sync_channel 容量 2N 形成背压,
/// 在途内存 ≤ 约 4N 块(默认 N≤4,1MiB/块 ≈ 16MiB 上限),
/// 与文件大小无关;任一环节出错即停线并传播首个错误。
fn run_chunk_pipeline<J, R>(
    jobs: impl Iterator<Item = Result<J>> + Send,
    process: &(dyn Fn(u32, J) -> Result<R> + Sync),
    mut consume: impl FnMut(u32, R) -> Result<()>,
) -> Result<()>
where
    J: Send,
    R: Send,
{
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 4);
    if workers == 1 {
        for (index, job) in jobs.enumerate() {
            let index = index as u32;
            consume(index, process(index, job?)?)?;
        }
        return Ok(());
    }
    let (job_tx, job_rx) =
        std::sync::mpsc::sync_channel::<(u32, Result<J>)>(workers * 2);
    let (result_tx, result_rx) =
        std::sync::mpsc::sync_channel::<(u32, Result<R>)>(workers * 2);
    let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
    std::thread::scope(|scope| {
        // reader:顺序编号投递,队列满时阻塞(背压)。
        let reader_result_tx = result_tx.clone();
        scope.spawn(move || {
            for (index, job) in jobs.enumerate() {
                let index = index as u32;
                match job {
                    Ok(job) => {
                        if job_tx.send((index, Ok(job))).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = reader_result_tx.send((index, Err(e)));
                        return;
                    }
                }
            }
        });
        for _ in 0..workers {
            let job_rx = job_rx.clone();
            let result_tx = result_tx.clone();
            scope.spawn(move || loop {
                let next = {
                    let rx = job_rx.lock().unwrap_or_else(|e| e.into_inner());
                    rx.recv()
                };
                let Ok((index, job)) = next else {
                    return;
                };
                let result = job.and_then(|job| process(index, job));
                if result_tx.send((index, result)).is_err() {
                    return;
                }
            });
        }
        drop(result_tx);
        // 有序写出:乱序到达先入缓冲,齐序才 consume。
        let mut pending: std::collections::BTreeMap<u32, Result<R>> =
            std::collections::BTreeMap::new();
        let mut next_index: u32 = 0;
        let mut first_error: Option<Error> = None;
        while let Ok((index, result)) = result_rx.recv() {
            pending.insert(index, result);
            while let Some(result) = pending.remove(&next_index) {
                match result.and_then(|r| consume(next_index, r)) {
                    Ok(()) => next_index += 1,
                    Err(e) => {
                        first_error = Some(e);
                        break;
                    }
                }
            }
            if first_error.is_some() {
                break;
            }
        }
        // 出错时关结果通道,worker/reader 随之退出不死锁。
        drop(result_rx);
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    })
}

/// 读 v2 头声明的明文总长(只读 24B 头,不解密);
/// v1 无总长/非 vault 文件返回 None。供解密缓存复用校验。
pub fn vault_plaintext_len(path: &Path) -> Option<u64> {
    use std::io::Read as _;
    let mut head = [0u8; 24];
    let mut file = fs::File::open(path).ok()?;
    let n = file.read(&mut head).ok()?;
    let (_, _, total, _) = parse_vault_header(&head[..n]).ok()?;
    total
}

fn parse_vault_header(packed: &[u8]) -> Result<(u8, [u8; 12], Option<u64>, &[u8])> {
    if packed.len() < 4 || &packed[..3] != b"LLF" {
        return Err(Error::Format("not a vault file"));
    }
    match packed[3] {
        2 => {
            if packed.len() < 24 {
                return Err(Error::Format("truncated vault file"));
            }
            let nonce: [u8; 12] = packed[4..16].try_into().unwrap();
            let total = u64::from_le_bytes(packed[16..24].try_into().unwrap());
            Ok((2, nonce, Some(total), &packed[..24]))
        }
        1 => {
            if packed.len() < 16 {
                return Err(Error::Format("truncated vault file"));
            }
            let nonce: [u8; 12] = packed[4..16].try_into().unwrap();
            Ok((1, nonce, None, &packed[..16]))
        }
        _ => Err(Error::Format("unsupported vault version")),
    }
}

fn tmp_sibling(path: &Path) -> std::path::PathBuf {
    let mut rnd = [0u8; 4];
    let _ = llcrypto::random_bytes(&mut rnd);
    let name = format!(
        "{}.tmp{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        u32::from_le_bytes(rnd)
    );
    path.with_file_name(name)
}

fn finish_tmp(result: Result<()>, tmp: &Path, out_path: &Path) -> Result<()> {
    match result {
        Ok(()) => {
            fs::rename(tmp, out_path)?;
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(tmp);
            Err(e)
        }
    }
}

fn read_full<R: Read>(src: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match src.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

// ------------------------------------------------------------ 备份 LLBK

/// 备份文件加密封装:
/// - v2(写入):头 37B "LLBK"+0x02+轮数 u32LE(600000)+salt16+nonce12;
/// - v1(兼容读):头 33B "LLBK"+0x01+salt16+nonce12,轮数固定 150000;
/// - PBKDF2-HMAC-SHA256(口令 UTF-8, dkLen 32)→ AES-256-GCM,AAD 空;
/// - v2 轮数读取区间 [100000, 10000000],越界拒绝(防 KDF DoS 头)。
pub struct BackupCodec;

pub const BACKUP_KDF_ITERATIONS: u32 = 600_000;
pub const BACKUP_LEGACY_KDF_ITERATIONS: u32 = 150_000;

impl BackupCodec {
    pub fn encrypt(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>> {
        let mut salt = [0u8; 16];
        let mut nonce = [0u8; 12];
        if !llcrypto::random_bytes(&mut salt) || !llcrypto::random_bytes(&mut nonce) {
            return Err(Error::Io("random source failed".into()));
        }
        Ok(Self::encrypt_with_params(
            plaintext,
            passphrase,
            BACKUP_KDF_ITERATIONS,
            &salt,
            &nonce,
        ))
    }

    pub fn encrypt_with_params(
        plaintext: &[u8],
        passphrase: &str,
        iterations: u32,
        salt: &[u8; 16],
        nonce: &[u8; 12],
    ) -> Vec<u8> {
        let key = llcrypto::pbkdf2_hmac_sha256_32(passphrase.as_bytes(), salt, iterations);
        let ct_tag = llcrypto::aes256_gcm_encrypt(&key, nonce, &[], plaintext);
        let mut out = Vec::with_capacity(37 + ct_tag.len());
        out.extend_from_slice(b"LLBK");
        out.push(2);
        out.extend_from_slice(&iterations.to_le_bytes());
        out.extend_from_slice(salt);
        out.extend_from_slice(nonce);
        out.extend_from_slice(&ct_tag);
        out
    }

    pub fn decrypt(packed: &[u8], passphrase: &str) -> Result<Vec<u8>> {
        if packed.len() < 4 + 1 + 16 + 12 + 16 || &packed[..4] != b"LLBK" {
            return Err(Error::Format("not a LittleLaw backup file"));
        }
        let (iterations, salt_at) = match packed[4] {
            2 => {
                if packed.len() < 4 + 1 + 4 + 16 + 12 + 16 {
                    return Err(Error::Format("backup header incomplete"));
                }
                let iterations =
                    u32::from_le_bytes(packed[5..9].try_into().unwrap());
                if !(100_000..=10_000_000).contains(&iterations) {
                    return Err(Error::Format("backup KDF parameters out of range"));
                }
                (iterations, 9)
            }
            1 => (BACKUP_LEGACY_KDF_ITERATIONS, 5),
            _ => return Err(Error::Format("unsupported backup version")),
        };
        let salt = &packed[salt_at..salt_at + 16];
        let nonce: [u8; 12] = packed[salt_at + 16..salt_at + 28].try_into().unwrap();
        let key = llcrypto::pbkdf2_hmac_sha256_32(passphrase.as_bytes(), salt, iterations);
        llcrypto::aes256_gcm_decrypt(&key, &nonce, &[], &packed[salt_at + 28..])
            .ok_or(Error::Auth)
    }
}

// ------------------------------------------------------------ 令牌轮换

/// 配对令牌轮换:hex(SHA256("ll-token-v2|" || ECDH 共享 32B ||
/// "|" + offerToken))。对方证书缺失/无效直接报错,绝不退化为
/// 可由截获者独立算出的值(与 Dart pairing 同口径)。
pub fn rotate_session_token(
    priv_scalar: &[u8; 32],
    peer_cert_der: &[u8],
    offer_token: &str,
) -> Result<String> {
    if peer_cert_der.is_empty() {
        return Err(Error::Arg(
            "peer cert missing; upgrade the other device and re-pair",
        ));
    }
    let peer_pub = identity::public_point65_of_cert_der(peer_cert_der)?;
    let shared = llcrypto::p256_ecdh(priv_scalar, &peer_pub).ok_or(Error::Key)?;
    Ok(rotated_token_from_shared(&shared, offer_token))
}

pub fn rotated_token_from_shared(shared32: &[u8; 32], offer_token: &str) -> String {
    let mut material = Vec::with_capacity(11 + 32 + 1 + offer_token.len());
    material.extend_from_slice(b"ll-token-v2|");
    material.extend_from_slice(shared32);
    material.push(b'|');
    material.extend_from_slice(offer_token.as_bytes());
    hex_encode(&llcrypto::sha256(&material))
}
