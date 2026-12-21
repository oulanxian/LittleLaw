//! FileVault 大文件流式加解密吞吐基准(手动运行):
//! cargo test -p llcore --release --test vault_stream_bench -- --ignored --nocapture
//! 验证 1MiB 分块流式:内存占用与文件大小无关(单块缓冲),
//! 吞吐为 AES-256-GCM 硬件加速量级。

use std::io::Write;
use std::time::Instant;

use llcore::crypto::FileVault;

#[test]
#[ignore = "benchmark: run with --release --ignored --nocapture"]
fn vault_large_file_throughput() {
    // /tmp 可能是小 tmpfs,基准文件放 target 目录。
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("llcore-vault-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let plain = dir.join("big.bin");
    let enc = dir.join("big.bin.llenc");
    let back = dir.join("big.out");
    let size_mb: u64 = std::env::var("VAULT_BENCH_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256);
    {
        let mut file = std::fs::File::create(&plain).unwrap();
        let chunk = vec![0xA5u8; 1024 * 1024];
        for _ in 0..size_mb {
            file.write_all(&chunk).unwrap();
        }
        file.sync_all().unwrap();
    }
    let vault = FileVault::from_key([7u8; 32]);

    let start = Instant::now();
    vault.encrypt_file(&plain, &enc).unwrap();
    let enc_secs = start.elapsed().as_secs_f64();

    let start = Instant::now();
    vault.decrypt_file(&enc, &back).unwrap();
    let dec_secs = start.elapsed().as_secs_f64();

    assert_eq!(
        std::fs::metadata(&back).unwrap().len(),
        size_mb * 1024 * 1024
    );
    println!(
        "vault {size_mb}MiB encrypt {:.2}s ({:.0} MiB/s) decrypt {:.2}s ({:.0} MiB/s)",
        enc_secs,
        size_mb as f64 / enc_secs,
        dec_secs,
        size_mb as f64 / dec_secs
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "benchmark: raw AES-256-GCM chunk throughput"]
fn raw_aes_gcm_chunk_throughput() {
    let key = [7u8; 32];
    let nonce = [3u8; 12];
    let chunk = vec![0xA5u8; 1024 * 1024];
    let start = Instant::now();
    let mut total = 0usize;
    for _ in 0..256 {
        let ct = llcrypto::aes256_gcm_encrypt(&key, &nonce, &[], &chunk);
        total += ct.len();
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "raw aes256-gcm 256MiB in 1MiB chunks: {secs:.2}s ({:.0} MiB/s) total={total}",
        256.0 / secs
    );
}
