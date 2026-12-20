# native — LittleLaw Rust 内核

Cargo workspace,两个成员:

| crate | 定位 | 对外接口 |
|---|---|---|
| `llcrypto` | 密码学原语(SHA-256/AES-GCM/PBKDF2/P-256),既有 crate 原地保留 | C ABI `ll_*`(Dart FFI 在用)+ 安全 Rust API |
| `llcore` | 内核主 crate:身份等上层通路,后续协议/状态机迁入处 | C ABI `llcore_*`,头文件 `llcore/include/llcore.h` |

## llcrypto 如何合并

**原地作 workspace 成员,不移动目录。** `core/hook/build.dart` 仍在
`native/llcrypto/` 内执行 `cargo build --release --target <triple>`
(只构建当前包 llcrypto),并自设 `CARGO_TARGET_DIR`,产物
`libllcrypto.{so,dylib,dll}` 路径不变,Dart 侧零改动。
`[profile.release]` 从 llcrypto 移到 workspace 根 `Cargo.toml`
(member 内的 profile 段会被 cargo 忽略),发布参数不变;
锁文件统一为 `native/Cargo.lock`。
本地手动构建的 target 目录随 workspace 移到 `native/target/`(已 gitignore)。

llcore 以 path 依赖引用 llcrypto 的 rlib,复用其安全 Rust API
(P-256/SHA-256/AES-256-GCM/PBKDF2/随机),不重复引入密码学依赖;
新增依赖只有纯 Rust 的 lzma-rs(LLB3 LZMA-alone)、flate2
(miniz 后端,LLB2 gzip 兼容解)与 rusqlite(bundled 静态编入
SQLite amalgamation,阶段 3 store),JSON/base64/hex/DER 均手写。注意:llcore 的 cdylib/staticlib 因此也带
`ll_*` 符号,不要把 libllcore 与 libllcrypto 两个静态库同时链进
同一二进制(符号重复);将来 Dart 切到 llcore 时应只链一个。

## llcore ABI(v4,阶段 2 身份/加密/OOB + 阶段 3 store + 阶段 4 sync)

整块 buffer 进出、调用方分配输出、无堆所有权跨边界;字符串入参为
UTF-8 指针+长度,变长输出走 (out, out_cap, out_len) 三元组
(缓冲不足返回 -6 并回写所需长度,可探长重试)。错误码与 llcrypto
一致:0 成功,1 验签不匹配(仅 verify),-1 参数,-2 GCM 认证失败,
-3 IO/随机源,-4 密钥/点无效,新增 -5 格式无效,-6 缓冲不足,
-7 store 数据库错误。

- 阶段 1:身份密钥对生成/派生/ID/签名/验签
- 阶段 4:`llcore_abi_version()` → 4、sync 引擎句柄
  `llcore_sync_create/close` + `llcore_sync_call` JSON 分发(sans-IO:
  传输层喂 handleIncoming、投递 outcome.outgoing、处理 events;
  方法表见 llcore.h)。手写 protobuf 编解码含 Dart 显式赋值存在性
  (present 位掩码),金标 `llcore/tests/golden/sync_vectors.json`
  (core/tool/gen_sync_golden.dart 生成)解码→重编码逐字节一致;
  双向互通实测 `core/tool/sync_interop_check.dart`(dart run)。
- 阶段 5:discovery/pairing/transfer/rendezvous sans-IO 状态机
  (Rust API,门面 FFI/传输层接入中)
- 阶段 3:`llcore_abi_version()` → 3、store 句柄
  `llcore_store_open/close/checkpoint/set_self_id/local_epoch` +
  `llcore_store_call` JSON 方法分发(peers/messages/ops/groups/
  unpair outbox 全 CRUD,方法表见 llcore.h)。句柄是 ABI 唯一所有权
  转移;store_call 有副作用,探长后须同请求连续重试(回放缓存结果,
  不重复执行)。Rust 侧 `llcore::store::Store` 与 Dart Store 同库
  互读:基础 DDL + 增量迁移顺序/回填原样复刻,单连接 Mutex 等价
  Dart 同步语义。样本库 `llcore/tests/golden/store_sample.db` 由
  `core/tool/gen_store_sample.dart` 用现版 Dart Store 生成
  (须 `dart run`,sqlite3 走 native assets hook)。
- 证书/私钥:`llcore_cert_build/pem_encode/pem_decode/fingerprint/
  public_key/device_id`、`llcore_sas_pin`、`llcore_key_pem_encode/parse`
  (SEC1 写、SEC1/PKCS#8 读)
- 身份文件:`llcore_identity_load_or_create`(三文件原子写,JSON 输出)、
  `llcore_identity_rename`
- 加密:`llcore_ecdh`、`llcore_sign_digest`、`llcore_token_rotate`、
  `llcore_secure_encrypt/decrypt`、`llcore_vault_*`(内存/文件/密钥)、
  `llcore_backup_encrypt/decrypt`(LLBK v2 写、v1/v2 读)
- OOB:`llcore_oob_encode/decode`(LLB3 写、LLB1/2/3 读,结构化 JSON
  进出)、`llcore_lan_oob_encode/decode`(LLT1)、`llcore_base45_*`、
  `llcore_qr_split/parse_frame/reassemble`(LLQ3 写、LLQ2 兼容读)

字节格式与 Dart 现版逐字节兼容,由金标向量冻结:
`core/tool/gen_golden.dart` 用现 Dart core + 固定种子生成
`llcore/tests/golden/vectors.json`(生成时 Dart 解码侧回读自验),
`llcore/tests/golden.rs` 校验 Rust 解 Dart 产物与 Rust 产物一致性
(确定性格式逐字节;证书签名 Dart 侧随机 k,按 TBS 字段级比对+
验签+指纹自洽;LLB3 的 LZMA 编码器实现不同,互解一致不要求同字节)。

## 构建与测试

```sh
cd native
cargo test            # 两个成员全测,含 c_abi.rs/store_c_abi.rs
                      # (模拟 C 调用方)、golden.rs(金标向量兼容面)
                      # 与 store.rs(样本直读/老 schema 升级/CRUD 语义)
cargo build --release -p llcore
```

尚未接入 Dart/app:本阶段只完成 Rust 侧迁移与兼容冻结,接入时再改 hook 与绑定。
