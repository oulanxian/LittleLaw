/*
 * llcore — LittleLaw Rust 内核 C ABI(v5)。
 *
 * 约定:整块 buffer 进出,所有输出缓冲由调用方分配,无堆所有权跨
 * 边界转移,无需调用任何 free 函数。字符串入参为 UTF-8 指针+长度
 * (不要求 NUL 结尾);变长输出走 (out, out_cap, out_len) 三元组:
 * 缓冲不足返回 LLCORE_ERR_BUFFER 并在 *out_len 回写所需长度,
 * 可先以 out=NULL、out_cap=0 探长后重试;文本输出不带 NUL 终止符,
 * 长度以 *out_len 为准。定长输出尺寸见各函数注释。
 * 阶段 3 起含 store 句柄(llcore_store_*):唯一的所有权转移,
 * open 产出不透明句柄,close 释放;CRUD 走 JSON 方法分发。
 * 阶段 5 起含门面引擎句柄(llcore_engine_*):聚合 store/sync/
 * discovery/pairing/transfer/rendezvous 的 JSON 前缀分发。
 * 字节格式与 Dart 现版逐字节兼容(金标向量 tests/golden/vectors.json):
 * 私钥标量 32B;公钥未压缩点 65B(0x04 || X || Y);签名 r || s 64B
 * (ECDSA-P256,SHA-256,RFC6979,无 low-S 规范化)。
 */
#ifndef LLCORE_H
#define LLCORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* 错误码(与 llcrypto ll_* 对齐,llcore 新增 -5/-6/-7) */
#define LLCORE_OK 0
#define LLCORE_INVALID_SIGNATURE 1 /* 仅 verify:签名不匹配 */
#define LLCORE_ERR_ARG (-1)        /* 空指针/长度/参数无效 */
#define LLCORE_ERR_AUTH (-2)       /* GCM 认证失败(篡改/口令错) */
#define LLCORE_ERR_IO (-3)         /* IO/随机源失败 */
#define LLCORE_ERR_KEY (-4)        /* 私钥标量或公钥点无效 */
#define LLCORE_ERR_FORMAT (-5)     /* 格式/解析无效、版本不支持 */
#define LLCORE_ERR_BUFFER (-6)     /* 输出缓冲不足,*out_len 为所需长度 */
#define LLCORE_ERR_STORE (-7)      /* store 数据库错误(SQLite/对端不存在等) */

/* 定长缓冲尺寸 */
#define LLCORE_PRIV_KEY_LEN 32
#define LLCORE_PUB_KEY_LEN 65
#define LLCORE_SIGNATURE_LEN 64
#define LLCORE_IDENTITY_ID_LEN 32
#define LLCORE_FINGERPRINT_HEX_LEN 64
#define LLCORE_SAS_PIN_LEN 6

/* ABI 版本,当前为 5。调用方据此判断绑定是否匹配。 */
uint32_t llcore_abi_version(void);

/* 本线程最近一次 llcore_engine_create/llcore_engine_call 失败的
 * 明细文本(UTF-8,无 NUL):错误码只是粗分类(如 -3 同时覆盖建
 * 目录/写身份文件/随机源),明细含具体操作、路径与 OS 错误号。
 * 变长输出三元组,缓冲不足返回 LLCORE_ERR_BUFFER 并回写所需
 * 长度;无失败记录时长度为 0。须在失败后同线程立即取。 */
int llcore_last_error_message(uint8_t *out, size_t out_cap, size_t *out_len);

/* ------------------------------------------------ 身份密钥(阶段 1) */

/* 生成新身份密钥对:priv_out 写私钥标量 32B,pub_out 写公钥点 65B。
 * 私钥的保管与清零由调用方负责。 */
int llcore_identity_generate(uint8_t *priv_out, uint8_t *pub_out);

/* 由私钥标量 priv32 派生公钥点,pub_out 写 65B。标量无效返回 LLCORE_ERR_KEY。 */
int llcore_identity_public_key(const uint8_t *priv32, uint8_t *pub_out);

/* 身份 ID:公钥点 pub65 的 SHA-256 指纹,out 写 32B。公钥无效返回 LLCORE_ERR_KEY。 */
int llcore_identity_id(const uint8_t *pub65, uint8_t *out);

/* 身份签名:对 msg[0..msg_len) 签名,sig_out 写 r||s 64B。
 * msg_len 为 0 时 msg 可为 NULL。 */
int llcore_identity_sign(const uint8_t *priv32, const uint8_t *msg,
                         size_t msg_len, uint8_t *sig_out);

/* 身份验签:LLCORE_OK 有效,LLCORE_INVALID_SIGNATURE 不匹配,
 * 负数为参数/密钥错误。msg_len 为 0 时 msg 可为 NULL。 */
int llcore_identity_verify(const uint8_t *pub65, const uint8_t *msg,
                           size_t msg_len, const uint8_t *sig64);

/* ------------------------------------------------ 证书/私钥 PEM */

/* 构建自签证书 DER:CN=device_id,serial/not_before_unix 由调用方给
 * (生产路径取当前毫秒时间戳/秒;notAfter = notBefore + 7300 天)。
 * 变长输出三元组。 */
int llcore_cert_build(const uint8_t *priv32, const uint8_t *device_id,
                      size_t device_id_len, uint64_t serial,
                      int64_t not_before_unix, uint8_t *out, size_t out_cap,
                      size_t *out_len);

/* 证书 DER -> PEM。变长输出三元组。 */
int llcore_cert_pem_encode(const uint8_t *cert_der, size_t cert_der_len,
                           uint8_t *out, size_t out_cap, size_t *out_len);

/* 证书 PEM -> DER。变长输出三元组。 */
int llcore_cert_pem_decode(const uint8_t *cert_pem, size_t cert_pem_len,
                           uint8_t *out, size_t out_cap, size_t *out_len);

/* 证书指纹 SHA256(DER) hex,out64 写 64 字符(无 NUL)。 */
int llcore_cert_fingerprint(const uint8_t *cert_der, size_t cert_der_len,
                            uint8_t *out64);

/* 证书公钥点,pub_out 写 65B。 */
int llcore_cert_public_key(const uint8_t *cert_der, size_t cert_der_len,
                           uint8_t *pub_out);

/* 证书 subject CN(deviceId)。变长输出三元组;无 CN 返回 LLCORE_ERR_FORMAT。 */
int llcore_cert_device_id(const uint8_t *cert_der, size_t cert_der_len,
                          uint8_t *out, size_t out_cap, size_t *out_len);

/* SAS 6 位数字,out6 写 6 字符(无 NUL);入参为两个 64 字符指纹 hex。 */
int llcore_sas_pin(const uint8_t *fingerprint_a64,
                   const uint8_t *fingerprint_b64, uint8_t *out6);

/* 私钥标量 -> SEC1 PEM。标量保留 32 字节，变长输出三元组。 */
int llcore_key_pem_encode(const uint8_t *priv32, uint8_t *out, size_t out_cap,
                          size_t *out_len);

/* 私钥 PEM(SEC1/PKCS#8)-> 标量,priv_out 写 32B。 */
int llcore_key_pem_parse(const uint8_t *key_pem, size_t key_pem_len,
                         uint8_t *priv_out);

/* ------------------------------------------------ 身份文件 */

/* 加载或创建身份三文件(dir 下 identity.crt/.key/.json,原子写)。
 * device_name/device_model 长度为 0 表示缺省。输出 JSON:
 * {"deviceId","deviceName","deviceModel","certPem","keyPem","fingerprint"}
 * 变长输出三元组(探长调用也会真实执行加载/创建,幂等)。 */
int llcore_identity_load_or_create(const uint8_t *dir, size_t dir_len,
                                   const uint8_t *device_name,
                                   size_t device_name_len,
                                   const uint8_t *device_model,
                                   size_t device_model_len, uint8_t *out,
                                   size_t out_cap, size_t *out_len);

/* 持久化改名(只改 identity.json 的 deviceName)。 */
int llcore_identity_rename(const uint8_t *dir, size_t dir_len,
                           const uint8_t *new_name, size_t new_name_len);

/* ------------------------------------------------ ECDH/令牌轮换 */

/* ECDH 共享秘密(x 坐标),out32 写 32B。 */
int llcore_ecdh(const uint8_t *priv32, const uint8_t *peer_pub65,
                uint8_t *out32);

/* 对 32B 摘要直接签名(不二次哈希),sig_out 写 r||s 64B。 */
int llcore_sign_digest(const uint8_t *priv32, const uint8_t *digest32,
                       uint8_t *sig_out);

/* 配对令牌轮换:hex(SHA256("ll-token-v2|" || ECDH || "|" + offer)),
 * out64 写 64 字符(无 NUL)。对方证书缺失/无效报错,绝不退化。 */
int llcore_token_rotate(const uint8_t *priv32, const uint8_t *peer_cert_der,
                        size_t peer_cert_der_len, const uint8_t *offer_token,
                        size_t offer_token_len, uint8_t *out64);

/* ------------------------------------------------ SecureCodec */

/* 端到端加密:key=SHA256("littlelaw-e2e-v1:"+token),AES-256-GCM,
 * 输出 nonce12||ct||tag16。aad 由调用方给(len=0 可为 NULL)。
 * 变长输出三元组。 */
int llcore_secure_encrypt(const uint8_t *token, size_t token_len,
                          const uint8_t *aad, size_t aad_len,
                          const uint8_t *plaintext, size_t plaintext_len,
                          uint8_t *out, size_t out_cap, size_t *out_len);

/* 端到端解密;认证失败返回 LLCORE_ERR_AUTH。变长输出三元组。 */
int llcore_secure_decrypt(const uint8_t *token, size_t token_len,
                          const uint8_t *aad, size_t aad_len,
                          const uint8_t *packed, size_t packed_len,
                          uint8_t *out, size_t out_cap, size_t *out_len);

/* ------------------------------------------------ FileVault */

/* 打开/创建 dir/vault.key(裸 32B),主密钥写 key_out 32B。 */
int llcore_vault_key_open(const uint8_t *dir, size_t dir_len, uint8_t *key_out);

/* 内存版 vault 加密(LLF v2)。变长输出三元组。 */
int llcore_vault_encrypt(const uint8_t *key32, const uint8_t *plaintext,
                         size_t plaintext_len, uint8_t *out, size_t out_cap,
                         size_t *out_len);

/* 内存版 vault 解密(兼容 LLF v1/v2)。变长输出三元组。 */
int llcore_vault_decrypt(const uint8_t *key32, const uint8_t *packed,
                         size_t packed_len, uint8_t *out, size_t out_cap,
                         size_t *out_len);

/* 文件版 vault 加密(1MiB 分块流式,临时文件+rename 原子落盘)。 */
int llcore_vault_encrypt_file(const uint8_t *key32, const uint8_t *plain_path,
                              size_t plain_path_len, const uint8_t *out_path,
                              size_t out_path_len);

/* 文件版 vault 解密(兼容 v1/v2,全部校验通过才落目标文件)。 */
int llcore_vault_decrypt_file(const uint8_t *key32, const uint8_t *enc_path,
                              size_t enc_path_len, const uint8_t *out_path,
                              size_t out_path_len);

/* ------------------------------------------------ 备份 LLBK */

/* 备份加密(LLBK v2,PBKDF2-HMAC-SHA256 600000 轮 + AES-256-GCM)。
 * 变长输出三元组。 */
int llcore_backup_encrypt(const uint8_t *passphrase, size_t passphrase_len,
                          const uint8_t *plaintext, size_t plaintext_len,
                          uint8_t *out, size_t out_cap, size_t *out_len);

/* 备份解密(兼容 v1/v2);口令错误返回 LLCORE_ERR_AUTH。变长输出三元组。 */
int llcore_backup_decrypt(const uint8_t *passphrase, size_t passphrase_len,
                          const uint8_t *packed, size_t packed_len, uint8_t *out,
                          size_t out_cap, size_t *out_len);

/* ------------------------------------------------ OOB / Base45 / QR */

/* OOB 结构化 JSON -> LLB3. 文本。JSON 字段:
 * {"type":"offer"|"answer","deviceId","deviceName","platform",
 *  "fingerprint","deviceModel","certDer"(base64url,可空),"token",
 *  "sdp"(可 null),"candidates":[JSON 字符串],"rendezvousUrl"(可 null),
 *  "addresses":[...],"createdAtMs"}
 * 变长输出三元组。 */
int llcore_oob_encode(const uint8_t *api_json, size_t api_json_len,
                      uint8_t *out, size_t out_cap, size_t *out_len);

/* LLB1/2/3 文本 -> OOB 结构化 JSON(字段同上)。变长输出三元组。 */
int llcore_oob_decode(const uint8_t *encoded, size_t encoded_len, uint8_t *out,
                      size_t out_cap, size_t *out_len);

/* LAN 结构化 JSON -> LLT1. 文本。JSON 字段:
 * {"tapToken","addresses":[...],"deviceId","deviceName",
 *  "fingerprint","createdAtMs"}
 * 变长输出三元组。 */
int llcore_lan_oob_encode(const uint8_t *api_json, size_t api_json_len,
                          uint8_t *out, size_t out_cap, size_t *out_len);

/* LLT1. 文本 -> LAN 结构化 JSON(字段同上)。变长输出三元组。 */
int llcore_lan_oob_decode(const uint8_t *encoded, size_t encoded_len,
                          uint8_t *out, size_t out_cap, size_t *out_len);

/* Base45 编码(RFC 9285,字母表含空格)。变长输出三元组。 */
int llcore_base45_encode(const uint8_t *data, size_t data_len, uint8_t *out,
                         size_t out_cap, size_t *out_len);

/* Base45 解码。变长输出三元组。 */
int llcore_base45_decode(const uint8_t *encoded, size_t encoded_len,
                         uint8_t *out, size_t out_cap, size_t *out_len);

/* QR 分片:输出 JSON 字符串数组(LLQ3 帧,首帧带 SHA-256 digest;
 * chunk_size=0 取默认 200)。变长输出三元组。 */
int llcore_qr_split(const uint8_t *payload, size_t payload_len,
                    uint32_t chunk_size, uint8_t *out, size_t out_cap,
                    size_t *out_len);

/* 解析单帧(兼容 LLQ3/LLQ2):输出 JSON
 * {"total","seq","payload","batch","digest"};非分片帧返回
 * LLCORE_ERR_FORMAT。变长输出三元组。 */
int llcore_qr_parse_frame(const uint8_t *frame, size_t frame_len, uint8_t *out,
                          size_t out_cap, size_t *out_len);

/* 批量重组:入参 JSON 字符串数组(任意顺序帧),输出原载荷;
 * 不齐套/digest 终检失败返回 LLCORE_ERR_FORMAT。变长输出三元组。 */
int llcore_qr_reassemble(const uint8_t *frames_json, size_t frames_json_len,
                         uint8_t *out, size_t out_cap, size_t *out_len);

/* ------------------------------------------------ store(阶段 3) */

/* 不透明 store 句柄:llcore_store_open 产出,llcore_store_close 释放。
 * 单连接 + 内部互斥,句柄可跨线程共享调用(串行化执行)。 */
typedef struct llcore_store llcore_store_t;

/* 打开 store(不存在则创建并迁移;与 Dart Store 同库互读,
 * 生产路径为 <数据目录>/littlelaw.db,":memory:" 为内存库)。
 * 成功时 *out_handle 写句柄。 */
int llcore_store_open(const uint8_t *path, size_t path_len,
                      llcore_store_t **out_handle);

/* 关闭 store 并释放句柄;NULL 无操作。关闭后句柄不得再用。 */
void llcore_store_close(llcore_store_t *handle);

/* WAL 落盘压缩(备份前调用,保证 littlelaw.db 单文件完整)。 */
int llcore_store_checkpoint(llcore_store_t *handle);

/* 注入本机设备 ID(群收件人过滤用;空 = 未注入全保留)。 */
int llcore_store_set_self_id(llcore_store_t *handle, const uint8_t *id,
                             size_t id_len);

/* 本机序号纪元(懒生成并持久化到 meta),*out 写 int64。 */
int llcore_store_local_epoch(llcore_store_t *handle, int64_t *out);

/* store CRUD 分发:request 为 JSON {"method":"...", ...字段},
 * 结果 JSON 写变长输出三元组(无返回值的方法结果为 null)。
 * 注意副作用:探长(LLCORE_ERR_BUFFER)后须以逐字节相同的 request
 * 连续重试,此时只回放缓存结果不重复执行;期间插入其他请求会
 * 丢弃缓存。
 * 字段名与 Dart 模型一致(camelCase);op payload 走 payloadBase64。
 * 方法表(入参字段 -> 结果):
 *   peers:
 *     upsertPeer{peer}->null  getPeer{deviceId}->peer|null
 *     allPeers->peer[]  selfPeers->peer[]  removePeer{deviceId}
 *     setSelfDevice{deviceId,isSelf}  isSelfDevice{deviceId}->bool
 *     updatePeerSeen{deviceId,host,port,atMs}  updatePeerName{deviceId,name}
 *     setMyAppliedSeq{deviceId,seq}  setPeerAppliedSeq{deviceId,seq}
 *     setPeerEpoch{deviceId,epoch}  maxIssuedSeq{deviceId}->int
 *     clampPeerCursor{deviceId,cursor}->int
 *   messages/conversations:
 *     ensureConversation{convId,peerId}
 *     insertMessage{message}->bool(新消息)  getMessage{msgId}->message|null
 *     updateMessageText{msgId,text,entities}->bool
 *     listFileMessages{limit=500}->message[]
 *     listMediaMessages{convId,limit=500}->message[]
 *     fileStorageStats->{count,bytes}
 *     listMessages{convId,limit=200,before:{lamport,createdAtMs,msgId},
 *                  beforeLamport}->message[](旧->新)
 *     deleteMessages{convId,msgIds[]}  clearConversation{convId,removeConversation}
 *     deleteConversation{convId,purgeTombstones}->message[](被删)
 *     purgeTombstones{convId}  updateFileState{msgId,state,filePath}
 *     messagesWithFileState{state}->message[]  setSendState{msgId,state}
 *     nextLamport{convId}->int  observeLamport{convId,lamport}
 *     unreadIncoming{convId,myDeviceId}->string[]
 *     markRead{msgIds,authors}->int  markReadByIds{msgIds}->int
 *     updateReaction{msgId,deviceId,emoji}
 *     searchMessages{query,limit=200}->message[]
 *     findMessageByFileId{fileId,senderId}->message|null
 *     conversationSummaries{myDeviceId}->summary[]
 *   ops:
 *     appendOp{peerId,type,payloadBase64}->int(per-peer seq;
 *       peer 不存在返回 LLCORE_ERR_STORE 并回滚)
 *     opsSince{peerId,seq}->op[](过期 delete/clear 以 noop 占位)
 *     compactOps{peerId,ackedSeq}
 *   groups:
 *     insertGroup{group}  allGroups->group[]  getGroup{groupId}->group|null
 *     deleteGroup{groupId,keepMessages}  groupRecipients{groupId}->string[]
 *     removeFromAllGroups{deviceId}
 *   unpair outbox:
 *     queueUnpairNotice{peer}  unpairOutbox->peer[]
 *     clearUnpairNotice{deviceId}  updateUnpairHost{deviceId,host,port}
 *   id helpers:
 *     convIdFor{a,b}->string  groupConvId{groupId}->string
 * peer 字段:deviceId,deviceName,platform,certFingerprint,token,
 *   deviceModel,isSelfDevice,lastHost,lastPort,pairedAtMs,lastSeenMs,
 *   myAppliedSeq,peerAppliedSeq,peerEpoch,certDerBase64
 * message 字段:msgId,convId,senderId,lamport,createdAtMs,kind,text,
 *   fileId,fileName,fileSize,fileSha256,filePath,fileState,durationMs,
 *   read,reactions{deviceId:emoji},sendState,entities,expireAfterSec,
 *   albumId,spoiler,edited
 * op 字段:seq,peerId,type,payloadBase64
 * group 字段:id,name,createdAtMs,memberIds[]
 * summary 字段:convId,kind,text,fileName,atMs,senderId,unread */
int llcore_store_call(llcore_store_t *handle, const uint8_t *request,
                      size_t request_len, uint8_t *out, size_t out_cap,
                      size_t *out_len);

/* ------------------------------------------------ sync 引擎(阶段 4) */

/* 不透明 sync 句柄:llcore_sync_create 产出,llcore_sync_close 释放。
 * 引擎 sans-IO:传输层投递 outgoing、喂入 handleIncoming、告知
 * linkUp/linkDown;线协议与 Dart 版逐字节兼容(金标 sync_vectors.json)。 */
typedef struct llcore_sync llcore_sync_t;

/* 创建 sync 引擎,复用 store 句柄的同一连接;device_id 为本机 ID。 */
int llcore_sync_create(llcore_store_t *store_handle,
                       const uint8_t *device_id, size_t device_id_len,
                       llcore_sync_t **out_handle);

/* 关闭 sync 引擎并释放句柄;NULL 无操作。 */
void llcore_sync_close(llcore_sync_t *handle);

/* sync 方法分发:request JSON {"method":"...", ...字段},结果为
 * outcome JSON {"outgoing":[{"peerId","envelopeBase64","mailboxSafe"}],
 * "events":[{"type":...}],"message":message|null,"ok":bool|null}
 * (isOnline/linkKind/buildHello/mailboxSafe 返回各自小对象)。
 * 探长重试约定同 llcore_store_call(副作用不重复执行)。
 * 方法表:
 *   setProfile{profile:{deviceName,avatarPngBase64}|null}
 *   setRendezvousConnected{connected}
 *   linkUp{peerId} linkDown{peerId} isOnline{peerId}->{online}
 *   linkKind{peerId}->{kind:"direct"|"mailbox"|"offline"}
 *   buildHello{peerId}->{envelopeBase64}
 *   sendText{peerId,text,entities,expireAfterSec,msgId?,createdAtMs?}
 *   commitFileMessage{peerId,chat:{msgId,kind,text,fileId,fileName,
 *     fileSize,fileSha256,durationMs,entities,expireAfterSec,albumId,spoiler}}
 *   sendGroupText{groupId,text,...} commitGroupFileMessage{groupId,chat}
 *   deleteMessages{peerId,msgIds,clearAll}
 *   deleteGroupMessages{groupId,msgIds,clearAll}
 *   editMessage{msgId,text,entities} repushMessage{msgId}
 *   markFailed{msgId} markRead{convKey} setReaction{convKey,msgId,emoji}
 *   broadcastGroupSync{group,extraTargets,dissolve,avatarPngBase64}
 *   broadcastProfile{} sendClipboard{peerId,text}
 *   sendGroupClipboard{groupId,text} sendFileCancel{peerId,fileId}
 *   sendUnpairNotice{peerId}
 *   handleIncoming{peerId,envelopeBase64}(未知 peer 返回 ERR_STORE)
 *   resetPeerSyncState{peerId}
 *   mailboxSafe{envelopeBase64}->{mailboxSafe}
 * events type:messageAdded/messagesDeleted/clipboardReceived/
 *   peerStatusChanged/fileMessageArrived/fileCancelled/
 *   fileFetchRequested/fileDataReceived/fileDataAcked/
 *   callOfferReceived/callAnswerReceived/callCandidateReceived/
 *   callEndReceived/groupSynced/receiptsUpdated/reactionsChanged/
 *   messageStateChanged/profileReceived/groupAvatarReceived/
 *   unpairNoticeReceived */
int llcore_sync_call(llcore_sync_t *handle, const uint8_t *request,
                     size_t request_len, uint8_t *out, size_t out_cap,
                     size_t *out_len);

/* ------------------------------------------------ 门面引擎(阶段 5) */

/* 不透明门面引擎句柄:llcore_engine_create 产出,llcore_engine_close
 * 释放。聚合 store+sync+discovery+pairing+transfer+rendezvous,
 * 壳只绑这一对句柄即可驱动全部状态机。缺省 sans-IO(UDP/WS/gRPC
 * 传输与定时器归壳);config.transport.enabled=true 时真启动
 * 内核节点(TLS/gRPC 服务端+UDP 发现广播/监听+连出会话+维护
 * 线程推进 transfer/pairing tick),设备真在线、消息真投递/
 * 离线排队补投,事件经 engine.pollEvents/engine.tick drain。
 * 分发内部串行化,句柄可跨线程共享调用。 */
typedef struct llcore_engine llcore_engine_t;

/* 创建门面引擎。config 为 JSON 对象:
 *   {"dataDir":"<数据目录>",           与 identity 至少给一个
 *    "identity":{"deviceId","deviceName","deviceModel","certPem",
 *                "keyPem","fingerprint"?},  显式身份材料;
 *                缺省从 dataDir 加载或创建 identity 三文件
 *    "deviceId":"...",                  可选校验,须与身份一致
 *    "deviceName","deviceModel",        新建身份缺省名/型号
 *    "storePath":"...",                 缺省 <dataDir>/littlelaw.db,
 *                                        无 dataDir 时 ":memory:"
 *    "grpcPort":0,                      宣告/DeviceInfo 端口
 *    "platform":"ios",                  pairing 平台名(可选)
 *    "discoveryAnnounceIntervalMs":3000,
 *    "pairingRequestTimeoutMs":60000,
 *    "rendezvousEndpoint":"host:port",  公网直连端点(可选)
 *    "rendezvousHandshakeTimeoutMs":15000,
 *    "transfer":{"chunkSize","ackWindowBytes","maxFrameBytes",
 *                "stallTimeoutMs","maxRetries","retryDelayMs",
 *                "ackTimeoutMs"},
 *    "useVault":true,                   缺省有 dataDir 时开
 *    "remote":{"capability":"fullControl"|"accessibility"|
 *                "viewOnly",            缺省按 platform/构建目标
 *                (ios=viewOnly,android=accessibility,其余 full)
 *              "displays":[{id,width,height,scaleMilli,primary}],
 *              "allowedPermissions":{view,input,clipboard,file}},
 *    "transport":{"enabled":true,       真启动节点(须 dataDir,
 *                身份走 dataDir 三文件,不接受显式 identity)
 *                "grpcPort":47520,      缺省顶层 grpcPort/47520
 *                "bindIp":"0.0.0.0","discoveryPort":47521,
 *                "discoveryEnabled":true,
 *                "discoveryTargets":["host:port"],
 *                "includeLoopbackScan":false,
 *                "announceIntervalMs":3000,"scanIntervalMs":15000,
 *                "heartbeatIntervalMs":15000,
 *                "autoAcceptFiles":true,"encryptFilesAtRest":false,
 *                "rendezvousUrl":"wss://...","rendezvousEndpoint":"host:port",
 *                "rendezvousRootCertsPem":"-----BEGIN CERTIFICATE-----..."}}
 *                wss 校验根 PEM 整包;缺省读系统 CA 文件,
 *                再缺用内嵌 Mozilla 根集;壳注入优先
 * 构造即把 store 已配对对端令牌种入 rendezvous。 */
int llcore_engine_create(const uint8_t *config, size_t config_len,
                         llcore_engine_t **out_handle);

/* 关闭门面引擎并释放句柄;NULL 无操作。关闭后句柄不得再用。 */
void llcore_engine_close(llcore_engine_t *handle);

/* 门面方法分发:request JSON {"method":"<模块>.<方法>", ...字段},
 * 结果 outcome JSON 写变长输出三元组。探长重试约定同
 * llcore_store_call(逐字节相同 request 连续重试只回放缓存,
 * 副作用不重复执行)。
 * outcome 统一形状(新模块):{"outgoing":[...],"events":[...],
 * ...具名字段};outgoing 信封项 {peerId,envelopeBase64,mailboxSafe}
 * (discovery 数据报项 {kind:"datagram",datagramBase64});
 * rendezvous 另带 frames[{frameBase64,frameText}] 与
 * actions[{type:"connect"|"close",generation}|
 * {type:"scheduleReconnect",afterMs,generation}];
 * pairing 另带 completions[{requestId,response,responseBase64}] 与
 * response/responseBase64;字节一律 base64。各方法可选 nowMs
 * (缺省系统时钟),rendezvous 另可选 randU32(缺省随机源)。
 * sync./store. 转发既有分发:剥前缀后与 llcore_sync_call /
 * llcore_store_call 方法表、字段、结果形状完全一致。
 * 门面胶水:pairing 入账/解绑自动同步 rendezvous 令牌表;
 * rendezvous connected/disconnected 自动告知 sync;
 * transfer fileStateChanged 自动落 store;discovery 接受的
 * 已配对设备自动刷新 store 最近地址。
 * 方法表(入参字段 -> outcome 具名字段):
 *   engine:
 *     engine.info->{abiVersion,deviceId,deviceName,deviceModel,
 *       fingerprint,certPem,grpcPort,dataDir,vaultEnabled,
 *       transport 模式另带 transportRunning,discoveryPort,
 *       discoveryEnabled,rendezvousConnected,onlinePeerIds[]}
 *     engine.setGrpcPort{port}->{grpcPort}(同步 pairing;sans-IO)
 *     engine.tick{nowMs?,randU32?}->四状态机一次推进,
 *       events 带 module 标记,另带 expired/completions/frames/actions;
 *       transport 模式 tick 只 drain 真节点事件(推进在维护线程)
 *     engine.pollEvents{}->drain 真节点事件(transport 模式;
 *       events 带 module:sync/pairing/transfer/discovery/rendezvous/
 *       remote,含 pairCompleted/unpairCompleted 异步完成事件与
 *       remoteRequested 授权弹窗事件;另带 signals/transportRouted)
 *     engine.rescanDiscovery{} / engine.probeDevice{host}
 *     engine.ensureSession{peerId,host?,port?}
 *     engine.forceDisconnect{peerId}
 *     engine.createGroup{name,memberDeviceIds[]}->{group}
 *     engine.renameGroup/leaveGroup/dissolveGroup{groupId,...}
 *   transport 模式路由(真节点为数据源,未列方法明确报错):
 *     discovery.current/get/config/rescan/probe 真发现表;
 *     pairing.pendingRequests/respond/pinFor/myInfo 真状态;
 *     pairing.beginRemoteOffer/cancelRemoteOffer/
 *       pendingRemoteOfferToken/pendingDeliveryToken/
 *       acceptRemoteOffer/acceptRemoteAnswer{blob|blobJson}
 *       扫码引导码配对真状态(->{offerToken}|{peer});
 *       受邀方 acceptRemoteOffer 入账后组 answer 引导包,
 *       经 rendezvous.sendPairAnswer{to,blob}(中转推回)或
 *       pairing.deliverAnswerAt{host,port,answerBlob,
 *       expectedFingerprint}(直连回传,异步,完成事件
 *       answerDeliveryResult{host,ok,message})回传;
 *       邀请方收 answerDelivered{answerBlob} 事件后
 *       acceptRemoteAnswer 入账;
 *     pairing.localAddresses->{addresses[],grpcPort}
 *       本机局域网 IP:端口候选(多网卡列全,设备页展示
 *       供手动配对核对;壳系统枚举可与之取并集);
 *     pairing.makeLanPairCode{addresses?}
 *       ->{kind:"lan",code,addresses[],expiresAtMs,ttlSec}
 *       局域网二维码 LLT1.(IP:端口缺省 47520+指纹+一次性
 *       tap 令牌,2 分钟有效;addresses 缺省内核枚举本机
 *       IPv4,壳枚举更准时传入 host:port 或裸 IP);
 *       pairing.revokeLanPairCode{} 已展示码立即失效;
 *       pairing.acceptLanPairCode{code}
 *       ->{kind:"lan",accepted,message,peerId,peerInfo}
 *       扫码后直连对方 gRPC PairWithTap,不经中转(同步);
 *       pairing.classifyPairCode{code}
 *       ->{kind:"lan"|"remote"|"unknown"} 扫码自动分流;
 *     pairing.requestPair{deviceId}|{host,port,expectedFingerprint?}
 *       异步->{status:"started"},完成事件 pairCompleted
 *       {accepted,message,peerId,peerInfo};
 *     pairing.unpairLocal{deviceId} 异步->{status:"started",peer},
 *       完成事件 unpairCompleted{deviceId,ok,message};
 *     sync.sendText/sendGroupText 真投递(离线落库排队,Hello
 *       重放补投)->{message,ok,linkKind,online},outgoing 恒空;
 *     sync.linkKind/isOnline/markRead/setReaction/editMessage/
 *       deleteMessages/deleteGroupMessages/sendClipboard/
 *       sendGroupClipboard/resendMessage 真状态;
 *     transfer.sendFile{peerId|groupId,path,caption?,...}->{message}
 *     transfer.receiveFile{peerId,msgId} / cancelReceive{fileId};
 *     remote.* 本地双状态机+事件(入站 rendezvous signal 拦截;
 *       出站经真节点 send_signal 真路由,见 remote 节);
 *     store.* 直读真节点 store。
 *   discovery:
 *     discovery.config->{port,multicastGroup,protocolVersion,
 *       announceIntervalMs,scanIntervalMs,netWatchIntervalMs,
 *       watchdogSilenceMs,maxPendingDatagrams}
 *     discovery.buildAnnounce{grpcPort?,nowMs?}->
 *       {datagramBase64,timestampMs,device}
 *     discovery.parseAnnounce{datagramBase64,ownDeviceId?}->
 *       {valid,rejectReason,packet{magic,timestampMs,device,
 *        certDerBase64,signatureBase64}}
 *     discovery.handleDatagram{datagramBase64,host,srcPort,nowMs?}->
 *       {accepted,isNew,addressChanged,replyDue,device,rejectReason}
 *       events:deviceAccepted/datagramRejected
 *     discovery.current->{devices[]}  discovery.get{deviceId}->{device}
 *     discovery.expireStale{nowMs?}->{expired[]} + deviceExpired 事件
 *     discovery.noteStarted{nowMs?}  discovery.reset{}
 *     discovery.checkWatchdog{nowMs?,expectTraffic}->
 *       {watchdogFired,lastRecvAnyMs}
 *     discovery.scanRanges{addresses[],masks{addr:mask},unicastOnly,
 *       includeLoopbackScan}->{ranges[{base,baseAddress,hostBits}],
 *       broadcastAddresses[]}
 *     discovery.parseExtraTarget{target,discoveryPort?}->{target{host,port}|null}
 *     device 字段:{info{deviceId,deviceName,platform,certFingerprint,
 *       port,protocolVersion,deviceModel,certDerBase64},host,port,
 *       lastSeenMs};rejectReason:unparseable/badMagic/
 *       badProtocolVersion/emptyDeviceId/selfAnnouncement/badPort/
 *       nonPositiveTimestamp/missingCertOrSignature/
 *       fingerprintMismatch/fingerprintChanged/badSignature/
 *       replayOrStaleTimestamp
 *   pairing:(RPC 消息走 *Base64 protobuf,另给结构化 response)
 *     pairing.myInfo->{info}  pairing.pinFor{peerFingerprint}->{pin}
 *     pairing.setGrpcPort{port}  pairing.setRequestTimeoutMs{timeoutMs}
 *     pairing.onPairRequest{requestBase64,host,nowMs?}->
 *       {status:"pending"|"rejected",pending,response,responseBase64,
 *        completions}
 *     pairing.pendingRequests{nowMs?}->{pending[]} + pairRequested
 *       事件回放(UI 订阅晚到不丢)
 *     pairing.respond{requestId,accept,nowMs?}->{completions}
 *     pairing.tick{nowMs?}->{completions}
 *     pairing.onConfirmPair{requestBase64,nowMs?}->
 *       {response{ok,message},responseBase64}
 *     pairing.onCancelPair{requestBase64,nowMs?}->
 *       {response{ok},responseBase64,completion}
 *     pairing.generateTapToken{nowMs?}->{tapToken}
 *     pairing.revokeTapToken{}
 *     pairing.onPairWithTap{requestBase64,host,nowMs?}->
 *       {response{accepted,responder,sessionToken,message},
 *        responseBase64}
 *     pairing.makeLanPairCode{addresses?,nowMs?}
 *       ->{kind:"lan",code,addresses[],expiresAtMs,ttlSec}
 *       (sans-IO 可生成;acceptLanPairCode 须 transport)
 *     pairing.revokeLanPairCode{}
 *     pairing.classifyPairCode{code}->{kind}
 *     pairing.beginRemoteOffer{nowMs?}->{offerToken}
 *     pairing.cancelRemoteOffer{}
 *     pairing.pendingRemoteOfferToken->{offerToken}
 *     pairing.pendingDeliveryToken->{offerToken}
 *     pairing.acceptRemoteOffer{blob|blobJson,nowMs?}->{peer}
 *     pairing.acceptRemoteAnswer{blob|blobJson,nowMs?}->{peer}
 *     pairing.onDeliverAnswer{requestBase64,nowMs?}->
 *       {response{ok,message},responseBase64}
 *     pairing.beginDeliverAnswer{answerBlob}->{request,requestBase64}
 *     pairing.noteRemoteAnswer{answerBlob} + answerDelivered 事件
 *     pairing.onUnpair{requestBase64,callerDeviceId,callerToken}->
 *       {status:"done"|"unauthorized"|"deviceMismatch",response,
 *        responseBase64}
 *     pairing.applyRemoteUnpair{peerId}  pairing.unpairLocal{deviceId}
 *       ->{peer}  pairing.confirmUnpairDelivered{deviceId}
 *     pairing.unpairOutboxPlan->{peers[]}
 *     pairing.beginPairRequest{host,port,targetDeviceId?}->
 *       {requestId,request,requestBase64}
 *     pairing.onPairResponse{requestId,responseBase64,
 *       observedFingerprint?,expectedFingerprint?,targetDeviceId?,
 *       host,port}->{status:"confirm",request,requestBase64}|
 *       {status:"paired",peerInfo,token,observedFingerprint}|
 *       {status:"rejected",message}
 *     pairing.onConfirmResponse{requestId,responseBase64,nowMs?}
 *       ->同上 client outcome
 *     pairing.cancelOutgoingRequest{targetDeviceId}->
 *       {cancel{requestBase64,host,port}|null}
 *     pairing.beginTapPair{tapToken}->{request,requestBase64}
 *     pairing.onTapResponse{responseBase64,observedFingerprint?,
 *       expectedFingerprint,expectedDeviceId?,host,port,nowMs?}
 *       ->同上 client outcome
 *     pairing.shutdown->{completions}
 *     events:pairRequested{pending{requestId,requester,pin,host,
 *       deadlineMs}}/peersChanged/peerPaired{peer}/
 *       peerRemoved{deviceId,deviceName,remote,removedMessages[]}/
 *       answerDelivered{answerBlob}
 *   transfer:
 *     transfer.registerSource{fileId,path|dataBase64}->{hasSource}
 *     transfer.unregisterSource{fileId}  transfer.hasSource{fileId}
 *     transfer.isReceiving{fileId}->{receiving}
 *     transfer.isServing{peerId,fileId}->{serving}
 *     transfer.receivedBytes{fileId}->{receivedBytes}
 *     transfer.setVault{enabled}->{vaultEnabled}
 *     transfer.startReceive{peerId,msgId,fileId,fileName,fileSize?,
 *       fileSha256?,finalPath?,partPath?,memory?,initialDataBase64?,
 *       nowMs?}(finalPath 缺省 <dataDir>/received/<fileName 基名>,
 *       partPath 缺省 finalPath+".part";memory 时字节经
 *       memoryData 取回)
 *     transfer.handleFileData{peerId,envelopeBase64|
 *       frame{fileId,offset,dataBase64,last,attempt},nowMs?}
 *     transfer.handleFetchRequest{peerId,envelopeBase64|
 *       request{fileId,offset,attempt},nowMs?}
 *     transfer.handleFileDataAck{peerId,envelopeBase64|
 *       ack{fileId,ackedOffset,attempt},nowMs?}
 *     transfer.cancelReceive{fileId}
 *     transfer.handleFileCancel{peerId,fileId}
 *     transfer.purgeFile{fileId}
 *     transfer.noteUndelivered{peerId,envelopeBase64,nowMs?}
 *     transfer.tick{nowMs?}
 *     transfer.memoryData{fileId}->{dataBase64,bytes,finishedPath,
 *       discarded}  transfer.forgetMemory{fileId}
 *     events:progress{fileId,msgId,peerId,fileName,totalBytes,
 *       doneBytes,direction,state,error,via,bytesPerSec}/
 *       fileStateChanged{msgId,state,filePath}/
 *       receiveFinished{fileId,msgId,peerId,storedPath,totalBytes}/
 *       receiveFailed{...,reason{kind,message,...},received}/
 *       retrying{fileId,peerId,retry,maxRetries,reason}/
 *       serveStarted/serveFinished/serveAborted{peerId,fileId,...}
 *   rendezvous:
 *     rendezvous.state->{phase,generation,connected,onlinePeers[],
 *       backoffMs,nextDeadlineMs}
 *     rendezvous.setPeers{peers[{deviceId,token}]}
 *     rendezvous.syncPeersFromStore->{peerCount}
 *     rendezvous.upsertPeer{deviceId,token}
 *     rendezvous.removePeer{deviceId}
 *     rendezvous.setFallbackToken{token|null}
 *     rendezvous.setEndpoint{endpoint|null}
 *     rendezvous.start{nowMs?}  rendezvous.stop{}
 *     rendezvous.handleClosed{generation,nowMs?,randU32?}
 *     rendezvous.tick{nowMs?,randU32?}
 *     rendezvous.handleFrame{generation,frameText|frameBase64,
 *       nowMs?,randU32?}
 *     rendezvous.subscribePeers{}  rendezvous.subscribeIds{ids[]}
 *     rendezvous.sendSignal{to,payload{...}}
 *     rendezvous.sendOffer{to,sdp,candidates[{candidate,sdpMid,
 *       sdpMLineIndex}]}  rendezvous.sendAnswer 同形
 *     rendezvous.sendIce{to,candidates[]}
 *     rendezvous.sendPairAnswer{to,blob}
 *     rendezvous.pushMailbox{to,envelopeBase64}
 *     rendezvous.fetchMailbox{}  rendezvous.ackMail{ids[]}
 *     rendezvous.registerPushToken{token,platform}
 *     events:connected{serverTimeMs}/disconnected/
 *       peerOnline{peer{id,endpoint}}/peerOffline{id}/
 *       signal{from,payload}/pairAnswer{from,blob}/
 *       mail{id,from,envelopeBase64}/serverError{message}/
 *       error{message}/frameDropped{reason}/
 *       iceServers{iceServers,ttl,expiresAt,hasTurn,reason}
 *   webrtc:(ICE 服务器集,通话/远控建 PeerConnection 前取)
 *     webrtc.iceServers{nowMs?,forceRefresh?}
 *       ->{iceServers[{urls[],username?,credential?}],ttl,
 *         expiresAt,hasTurn,reason,pending,
 *         rendezvousConnected,frames[]}
 *       iceServers 直接喂 RTCConfiguration(STUN + TURN
 *       临时凭据,服务端经已认证中转连接签发并缓存,
 *       hello_ok 后预取、临近过期自动刷新);hasTurn=false
 *       时 reason 说明为何无 TURN(未配置中转/未连接/服务端
 *       未配 TURN/凭据过期),此时 iceServers 为空或仅
 *       STUN,不伪造;pending=true 表示刷新已触发,新集经
 *       rendezvous iceServers 事件上报(sans-IO 模式须把
 *       outcome.frames 写 WS;transport 模式 frames 恒空,
 *       另带 rendezvousConfigured)。ttl 为凭据剩余寿命秒。
 *   remote:(远控信令/授权,remote.rs 双状态机;画面媒体帧
 *     经 remote.sendMediaFrame/receiveMediaFrame 等帧进出
 *     facade,见下。信令载荷
 *     {kind:"remote",v:1,messageBase64} 经 rendezvous signal
 *     加密通道,两模式均真路由:sans-IO 帧进 outcome.frames
 *     由壳写 WS;transport 经真节点 Engine::send_signal 直写
 *     中转 WS(帧不回 outcome),入站 signal 在 pollEvents
 *     拦截转 module=remote 事件。中转未配置/未连接时出站
 *     排队待 tick/pollEvents 冲刷,outcome.transportRouted
 *     =false + queuedSignals 如实标注,不得假装已发出;
 *     transportRouted=true 表示队列已全部交给中转传输,
 *     signals[{to,payload}] 只报本次新生成,壳不得再手动
 *     投递。
 *     键鼠注入不在 facade 内:门控通过的输入以 remoteInput
 *     事件交平台注入层)
 *     remote.trustedAccess{action:"load"|"set"|"clear",
 *       peerId?,password?,permissions?} desktop UI only. Load once
 *       at startup. Set pins one paired device and replaces the
 *       previous grant. Clear ends active unattended sharing.
 *       Returns {enabled,peerId?,permissions?}, never credentials.
 *     remote.request{peerId,permissions{view,input,clipboard,
 *       file},capability?,mode?:"interactive"|"unattended",
 *       password?,reason?,nowMs?}->{state:"requesting",signals,
 *       frames,transportRouted,queuedSignals}
 *       (peerId 须已配对;input=false 申请 viewOnly)
 *     remote.respond{peerId,requestKey?,accept,permissions{view,input,
 *       clipboard,file},nowMs?}->{state,accepted,signals,...}
 *       (新客户端须原样回传 pendingRequest.requestKey 十进制字符串，
 *       避免 JSON 数值精度丢失。无待授权或请求不匹配时报错。
 *       以 accepted 和 session.permissions 为准，input=false 仅查看。)
 *     remote.end{peerId,nowMs?}->{ended,state,signals,...}
 *       (主控取消/断开、被控一键断开、待授权时等价拒绝;幂等)
 *     remote.sendInput{peerId,event{kind:"pointerDown"|
 *       "pointerUp"|"pointerMove"|"wheel"|"keyDown"|"keyUp"|
 *       "textInput"|"clipboard"|"annotation",x,y(0..1 归一化,
 *       或 xMicro/yMicro),displayId?,button(Qt::MouseButton int
 *       或 "left"/"right"/...),key(Qt::Key int 或键名),code?
 *       (HID usage 直给),text?,modifiers(Qt::KeyboardModifiers
 *       int 或 {shift,ctrl,alt,meta})},nowMs?}->{sent,signals}
 *       (未授权/ViewOnly/权限未授予报错,零字节上线;
 *       移动/滚轮节流合并,sent 可为 0,remote.flushInput 冲刷)
 *     remote.flushInput{nowMs?}->{sent,signals}
 *     remote.state->{remote{state:"idle"|"requesting"|
 *       "incoming"|"active",role,peerId,sessionId,capability,
 *       displays[],pendingRequest,hostSession,controllerSession,
 *       queuedSignals,transportRouted}}
 *     remote.configure{capability?,displays?,
 *       allowedPermissions?{view,input,clipboard,file}}
 *     remote.handleSignal{from,payload{kind:"remote",
 *       messageBase64},nowMs?}->入站信令手动路由(壳自备传输时)
 *     remote.tick{nowMs?} / remote.pollEvents{nowMs?}->
 *       超时/空闲/KeepAlive 推进,events module=remote
 *     events(module="remote"):remoteRequested{peerId,peerName,
 *       safetyCode,shortFingerprint,requestId,
 *       requestedCapability,requestedPermissions,capability,
 *       permissions,reason,deadlineMs}(触发授权弹窗)/
 *       remoteAccepted{role,peerId,session,displays?}/
 *       remoteRejected{peerId,reason,message}/
 *       remoteEnded{peerId,sessionId?,message,durationMs?}/
 *       remoteInput{peerId,event{kind,summary,displayId,x,y,
 *       xMicro,yMicro,button,pressed,code,modifiers,text,
 *       dataBase64,...}}/
 *       remoteInputDropped{summary,reason,message}/
 *       remoteRequestSent/remoteRequestRejected/
 *       remoteRequestExpired/remoteClipboard{format,dataBase64}/
 *       remotePasswordFailed/remoteMessageDropped{message}
 *     remote.public*:(公网远控,9 位设备 ID + 一次性
 *       验证码,未配对临时协助;被控以 9 位 ID 别名注册
 *       中继,默认 wss://littlelaw.joywiki.cc:9443/ws,
 *       验证码证明与键鼠经临时 ECDH 会话加密,中继不见
 *       明文。transport 模式别名第二连接由真节点驱动,
 *       事件经 pollEvents; sans-IO 模式 publicEnable 回
 *       aliasFrames/aliasActions,壳驱动第二条 WS 并以
 *       publicHandleFrame/publicHandleClosed/publicTick
 *       喂帧。事件 module=remote 且 public=true)
 *     remote.publicInfo/publicState->{public{publicId,
 *       publicIdWire,relayUrl,aliasStarted,aliasConnected,
 *       codeIssued,codeExpiresMs,requireClickConfirm,
 *       hostState,hostSession,pendingRequest,
 *       controllerState,controllerTarget,controllerSession,
 *       auditCount}}(remote.state 亦含 public 子对象)
 *     remote.publicEnable{url?,requireClickConfirm?
 *       (缺省 true 双因子;false 纯验证码,UI 须明示风险),
 *       permissions?,rootCertsPem?,nowMs?}->{publicId,code,
 *       codeExpiresMs,aliasConnected?/aliasFrames,
 *       aliasActions,aliasGeneration?,public,...}
 *       (发新码并注册别名;code 只回本机 UI 展示)
 *     remote.publicDisable{nowMs?}->断会话+撤销码+停别名
 *     remote.publicIssueCode{nowMs?}->{code,codeExpiresMs}
 *       (刷新验证码,旧码立即失效)
 *     remote.publicSetClickConfirm{requireClickConfirm}
 *     remote.publicResolve{deviceId:"XXX XXX XXX"}->{publicId,
 *       subscribed,online?}(订阅 presence 解析在线)
 *     remote.publicRequest{deviceId,code:"123456",
 *       permissions,capability?,reason?,nowMs?}->拨号;
 *       被控身份先验(指纹派生 ID)后才发验证码证明
 *     remote.publicRespond{accept,permissions,nowMs?}
 *       (被控弹窗确认/拒绝,accept 按 permissions 收紧)
 *     remote.publicSendInput{event,nowMs?}->{sent}
 *       (event 形状同 remote.sendInput)
 *     remote.publicFlushInput{nowMs?}->{sent}
 *     remote.publicEnd{nowMs?}->主控取消/断开或被控熔断
 *     remote.publicAudit->{audit[{type:codeIssued|
 *       attemptRejected|rateLimited|sessionAccepted|
 *       sessionEnded,from?,verdict?,clickConfirmed?,atMs}]}
 *     remote.publicHandleSignal{from,payload{kind:
 *       "remote_public",...},nowMs?}->入站手动路由
 *     remote.publicHandleFrame{generation,frameText|
 *       frameBase64,nowMs?} / publicHandleClosed{generation}
 *       / publicTick{nowMs?}->sans-IO 别名连接驱动,
 *       回 aliasFrames/aliasActions/aliasConnected
 *     public events:publicRequested{peerId,peerName,
 *       safetyCode,clickRequired,...}(触发授权弹窗)/
 *       publicHostVerified{peerId,peerFingerprint,
 *       safetyCode}/publicCodeRejected{role,verdict:
 *       wrong_code|code_expired|code_used|code_locked}/
 *       publicRejected{reason}/publicRateLimited/
 *       publicRendezvous{event}/publicMessageDropped,
 *       会话终态复用 remoteAccepted/remoteEnded/
 *       remoteInput 并带 public=true
 *     remote 媒体帧(被控帧注入/主控帧取出,授权会话与
 *     信令状态机同步,未授权零字节上线;传输为壳的
 *     DataChannel littlelaw-remote-media 或 RTP 轨):
 *     remote.mediaConfigure{codec:"vp8|vp9|av1|h264|h265|raw",
 *       allowRawFallback?,encodeHw?,decodeHw?,width?,height?,
 *       maxFps?}->{media}(缺省 vp8 不放原始帧;改配置重建
 *       收发端,下一帧须关键帧)
 *     remote.sendMediaFrame{payloadBase64,codec?,keyframe?,
 *       sequence(>=1 单调),width?,height?,displayId?,
 *       timestampMs?,bufferedAmount?,nowMs?}->{sent,
 *       droppedReason?,fragments,bytes,mediaFrames[
 *       {frameBase64}],media{policy{bitrateBps,fps,
 *       scaleDivisor,forceKeyframe},senderStats,...}}
 *       (被控已编码帧注入,分片逐片写 DataChannel)
 *     remote.sendCapturedFrame{dataBase64,format:"bgra|rgba|nv12",
 *       width,height,stride?,sequence,timestampMs?,nowMs?}
 *       同上(原始帧直通封装,须 allowRawFallback)
 *     remote.receiveMediaFrame{frameBase64,nowMs?}->{accepted,
 *       droppedReason?,media} + remoteMediaFrame 事件
 *       {frame{sessionId,codec,raw,keyframe,displayId,width,
 *       height,timestampMs,sequence,payloadBase64/dataBase64,
 *       format,atMs}}(主控喂分片,完整帧事件+入队)
 *     remote.pollMediaFrames{max?}->{mediaFrames[frame...]}
 *     remote.frameLatest{peerId?}->{frame|null}
 *     remote.frameStop{peerId?}->{stopped}
 *     remote.requestKeyframe{} / remote.sendQosFeedback{
 *       rttMs,lossPermille,encodeMs,queuedFrames,
 *       changedPermille}->{frameBase64}(反向控制字节)
 *     remote.handleMediaControl{frameBase64,nowMs?}->{applied,
 *       media}(被控应用 QoS/关键帧请求)
 *     remote.mediaState->{media{codec,allowRawFallback,width,
 *       height,maxFps,hostSessionId,controllerSessionId,
 *       waitingKeyframe,queuedFrames,policy,senderStats,
 *       receiverStats}};remote.state 亦含 media 子对象
 *   call:(通话信令,webrtc_bridge 状态机与 Dart CallManager
 *     同语义;信令走已认证 sync 信封不进离线邮箱,transport
 *     模式真节点活链路直投+入站 pollEvents 拦截转
 *     module=call 事件,sans-IO outgoing[] 交壳投递且
 *     transportRouted=false。媒体 PC 在壳侧(llwebrtc/
 *     平台 WebRTC),内核产 actions[] 壳执行后回报)
 *     call.start{peerId,video?,callId?,peerOnline?,muted?,
 *       cameraOff?,nowMs?} / call.request 同义
 *       ->{call,state,actions[],outgoing[],transportRouted}
 *     call.accept{nowMs?} / call.answer / call.respond{
 *       peerId?,accept,nowMs?} / call.reject{nowMs?}
 *     call.hangup{nowMs?} / call.end{peerId?,nowMs?}->{ended,...}
 *     call.state->{call{state:"idle|outgoing|incoming|
 *       connecting|active",peerId,callId,video,muted,
 *       cameraOff,generation,activeSinceMs/startedAtMs,
 *       lastReason}}
 *     call.setMuted{muted} / call.toggleMute{} /
 *       call.setCameraOff{cameraOff} / call.setVideoEnabled{
 *       enabled} + callMediaChanged{muted,cameraOff} 事件
 *       (壳据此开关本地音视频轨)
 *     call.localOffer{generation,sdp,nowMs?} /
 *       call.localAnswer{generation,sdp} /
 *       call.localCandidate{generation,candidate,sdpMid?,
 *       sdpMLineIndex?} / call.iceState{generation,state:
 *       "new|checking|connected|completed|disconnected|
 *       failed|closed",nowMs?} / call.fail{generation,reason?}
 *     call.handleEnvelope{from,envelopeBase64,nowMs?} 或
 *       {from,kind:"offer|answer|candidate|end",callId,sdp?,
 *       video?,accepted?,candidate?,sdpMid?,sdpMLineIndex?,
 *       reason?}(sans-IO 入站信令)
 *     call.tick{nowMs?} / call.pollEvents{nowMs?}(响铃/
 *       connecting/ICE 重启超时推进;engine.tick/pollEvents
 *       亦自动推进)
 *     call.sendMediaFrame{kind:"audio|video",codec?,
 *       payloadBase64,keyframe?,width?,height?,timestampMs?,
 *       nowMs?}->{accepted,droppedReason?:"muted|cameraOff|
 *       notInCall",sequence,frameBase64}(无 RTP 轨时编码帧
 *       LLCM 信封兜底,壳经 DataChannel 搬运)
 *     call.receiveMediaFrame{frameBase64,nowMs?}->{accepted,
 *       droppedReason?} + callMediaFrame{kind,codec,keyframe,
 *       sequence,timestampMs,width,height,payloadBase64,
 *       peerId,callId} 事件
 *     actions[]:{type:"createPeerConnection|closePeerConnection|
 *       createOffer|createAnswer|setRemoteDescription|
 *       addIceCandidate|createDataChannel|closeDataChannel",
 *       peerId,purpose,generation,sdp?,kind?,iceRestart?,
 *       candidate?,sdpMid?,sdpMLineIndex?,label?,ordered?}
 *     events(module="call"):callStateChanged{state,peerId,
 *       video,reason} 及别名 callRequested(来电)/callAccepted/
 *       callEnded{peerId,callId,video,reason}/callGlare{
 *       peerId,keptOutgoing}/callIceRestarting{peerId,attempt}/
 *       callMediaChanged/callMediaFrame/callActions{actions[]}
 *       (pollEvents 事件流内)/callSignalDropped/
 *       callSignalUndelivered
 *   backup:(与 Dart BackupManager 同格式 LLBK+zip 四文件;
 *     校验失败回 outcome{ok:false,error,restartRequired:
 *     false} 带详细原因,不动现有数据)
 *     backup.export{passphrase(>=6),path?}->{ok,bytes,
 *       files[{name,bytes}],path|dataBase64}(DB 走 VACUUM
 *       INTO 原子快照;backup.create 同义)
 *     backup.inspect{passphrase,path|dataBase64}->{ok,
 *       deviceId,deviceName,fingerprint,files}
 *     backup.restore{passphrase,path|dataBase64,mode?:
 *       "onRestart"(缺省)|"immediate"}->onRestart:{ok,
 *       pendingRestore:true,restartRequired:true,deviceId,
 *       message}(校验解包暂存,下次 engine_create 加载
 *       身份/DB 前原子应用+失败回滚,结果 engine.info.
 *       restore/backup.state.lastRestore);immediate 仅
 *       sans-IO:{ok,restored,rolledBack,restartRequired:
 *       true}(立即换文件并毒化引擎,壳须退出重启;
 *       transport 模式拒绝)
 *     backup.cancelPendingRestore{}->{cancelled}
 *     backup.state->{pendingRestore,restartRequired,
 *       lastRestore{applied,rolledBack,deviceId,message,atMs}|null}
 *   sync.<sync 方法表> / store.<store 方法表>:见上两节。 */
int llcore_engine_call(llcore_engine_t *handle, const uint8_t *request,
                       size_t request_len, uint8_t *out, size_t out_cap,
                       size_t *out_len);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* LLCORE_H */
