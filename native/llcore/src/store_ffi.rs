//! C ABI 增补(阶段 3):store 句柄 + JSON 方法分发。
//!
//! 与既有 ABI 约定一致:整块 buffer 进出、调用方分配输出缓冲、无堆
//! 所有权跨边界(句柄除外:llcore_store_open 产出不透明句柄,
//! llcore_store_close 释放,这是本 ABI 唯一的所有权转移)。
//! CRUD 统一走 llcore_store_call:入参 JSON {"method": "...", ...字段},
//! 出参 JSON 结果(无返回值的方法为 null);字段名与 Dart 模型一致
//! (camelCase),op payload 走 payloadBase64。方法表见 llcore.h。
//! 数据库错误返回 LLCORE_ERR_STORE,JSON/参数错误 LLCORE_ERR_ARG/FORMAT。
//!
//! 与纯函数 ABI 不同,store_call 有副作用:探长(ERR_BUFFER)后以同一
//! 请求重试时只回放缓存结果、不重复执行(否则 appendOp 会双写、
//! nextLamport 会烧号)。约定:探长与重试须连续且请求逐字节相同;
//! 期间插入其他请求会丢弃缓存,原请求再来将重新执行。

use std::ffi::c_void;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::slice;
use std::sync::Arc;

use crate::error::{Error, Result, LLCORE_ERR_ARG, LLCORE_ERR_BUFFER, LLCORE_OK};
use crate::json::{self, Value};
use crate::store::{ConvSummary, Group, Message, Op, Peer, Store};
use crate::util::{base64_decode, base64_encode};

fn guard<F: FnOnce() -> c_int>(f: F) -> c_int {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => LLCORE_ERR_ARG,
    }
}

/// # Safety
/// ptr 须可读 len 字节;len=0 时可为空。
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    Some(slice::from_raw_parts(ptr, len))
}

/// # Safety
/// 同上,且内容须为 UTF-8。
unsafe fn text<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    std::str::from_utf8(bytes(ptr, len)?).ok()
}

/// 句柄:store 本体 + 探长待取结果缓存(见模块注释)。
struct Handle {
    store: Arc<Store>,
    pending: std::sync::Mutex<Option<(String, Vec<u8>)>>,
}

/// # Safety
/// handle 须为 llcore_store_open 产出且未关闭。
unsafe fn handle_ref<'a>(handle: *mut c_void) -> Option<&'a Handle> {
    if handle.is_null() {
        return None;
    }
    Some(&*(handle as *const Handle))
}

/// # Safety
/// 同 handle_ref。
unsafe fn store<'a>(handle: *mut c_void) -> Option<&'a Store> {
    handle_ref(handle).map(|h| h.store.as_ref())
}

/// sync 引擎与 store_call 共用同一连接(阶段 4)。
///
/// # Safety
/// 同 handle_ref。
pub(crate) unsafe fn store_arc(handle: *mut c_void) -> Option<Arc<Store>> {
    handle_ref(handle).map(|h| Arc::clone(&h.store))
}

/// 打开 store(不存在则创建并迁移)。path 为 UTF-8 文件路径
/// (生产为 <数据目录>/littlelaw.db;":memory:" 为内存库)。
/// 成功时 *out_handle 写不透明句柄,须以 llcore_store_close 释放。
///
/// # Safety
/// path 可读 path_len 字节,out_handle 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_store_open(
    path: *const u8,
    path_len: usize,
    out_handle: *mut *mut c_void,
) -> c_int {
    guard(|| {
        let Some(path) = text(path, path_len) else {
            return LLCORE_ERR_ARG;
        };
        if out_handle.is_null() || path.is_empty() {
            return LLCORE_ERR_ARG;
        }
        let opened = if path == ":memory:" {
            Store::open_in_memory()
        } else {
            Store::open(Path::new(path))
        };
        match opened {
            Ok(s) => {
                let h = Handle {
                    store: Arc::new(s),
                    pending: std::sync::Mutex::new(None),
                };
                *out_handle = Box::into_raw(Box::new(h)) as *mut c_void;
                LLCORE_OK
            }
            Err(e) => e.code(),
        }
    })
}

/// 关闭 store 并释放句柄。handle 为 NULL 时无操作。
///
/// # Safety
/// handle 须为 llcore_store_open 产出且未关闭;关闭后不得再用。
#[no_mangle]
pub unsafe extern "C" fn llcore_store_close(handle: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() {
            drop(Box::from_raw(handle as *mut Handle));
        }
    }));
}

/// WAL 落盘压缩(备份前调用)。
///
/// # Safety
/// handle 须有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_store_checkpoint(handle: *mut c_void) -> c_int {
    guard(|| {
        let Some(s) = store(handle) else {
            return LLCORE_ERR_ARG;
        };
        match s.checkpoint() {
            Ok(()) => LLCORE_OK,
            Err(e) => e.code(),
        }
    })
}

/// 注入本机设备 ID(群收件人过滤用)。
///
/// # Safety
/// handle 须有效,id 可读 id_len 字节。
#[no_mangle]
pub unsafe extern "C" fn llcore_store_set_self_id(
    handle: *mut c_void,
    id: *const u8,
    id_len: usize,
) -> c_int {
    guard(|| {
        let (Some(s), Some(id)) = (store(handle), text(id, id_len)) else {
            return LLCORE_ERR_ARG;
        };
        s.set_self_device_id(id);
        LLCORE_OK
    })
}

/// 本机序号纪元(懒生成并持久化),*out 写 int64。
///
/// # Safety
/// handle 须有效,out 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_store_local_epoch(handle: *mut c_void, out: *mut i64) -> c_int {
    guard(|| {
        let Some(s) = store(handle) else {
            return LLCORE_ERR_ARG;
        };
        if out.is_null() {
            return LLCORE_ERR_ARG;
        }
        match s.local_epoch() {
            Ok(epoch) => {
                *out = epoch;
                LLCORE_OK
            }
            Err(e) => e.code(),
        }
    })
}

/// store CRUD 分发:request 为 JSON {"method":"...", ...},
/// 结果 JSON 写变长输出三元组(缓冲不足回写所需长度)。
///
/// # Safety
/// handle 须有效,request 可读 request_len 字节,
/// out 可写 out_cap 字节(out_cap=0 时可为空),out_len 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_store_call(
    handle: *mut c_void,
    request: *const u8,
    request_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let (Some(h), Some(req)) = (handle_ref(handle), text(request, request_len)) else {
            return LLCORE_ERR_ARG;
        };
        if out_len.is_null() {
            return LLCORE_ERR_ARG;
        }
        // 探长重试:同请求命中缓存则回放,不重复执行副作用。
        let mut pending = h.pending.lock().unwrap_or_else(|e| e.into_inner());
        let data = match pending.as_ref() {
            Some((cached_req, cached)) if cached_req == req => cached.clone(),
            _ => {
                *pending = None;
                match dispatch(&h.store, req) {
                    Ok(value) => value.to_json().into_bytes(),
                    Err(e) => return e.code(),
                }
            }
        };
        *out_len = data.len();
        if out_cap < data.len() {
            *pending = Some((req.to_string(), data));
            return LLCORE_ERR_BUFFER;
        }
        if !data.is_empty() {
            if out.is_null() {
                *pending = Some((req.to_string(), data));
                return LLCORE_ERR_ARG;
            }
            slice::from_raw_parts_mut(out, data.len()).copy_from_slice(&data);
        }
        *pending = None;
        LLCORE_OK
    })
}

// ------------------------------------------------------------ JSON 映射

fn arg_err() -> Error {
    Error::Arg("missing or invalid store call field")
}

fn req_str<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key).and_then(|x| x.as_str()).ok_or_else(arg_err)
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

fn req_i64(v: &Value, key: &str) -> Result<i64> {
    v.get(key).and_then(|x| x.as_i64()).ok_or_else(arg_err)
}

fn opt_i64(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(default)
}

fn opt_bool(v: &Value, key: &str) -> bool {
    matches!(v.get(key), Some(Value::Bool(true)))
}

fn str_array(v: &Value, key: &str) -> Result<Vec<String>> {
    let arr = v.get(key).and_then(|x| x.as_array()).ok_or_else(arg_err)?;
    arr.iter()
        .map(|x| x.as_str().map(|s| s.to_string()).ok_or_else(arg_err))
        .collect()
}

fn opt_value(s: &Option<String>) -> Value {
    match s {
        Some(s) => Value::str(s.clone()),
        None => Value::Null,
    }
}

fn opt_i64_value(n: &Option<i64>) -> Value {
    match n {
        Some(n) => Value::int(*n),
        None => Value::Null,
    }
}

pub(crate) fn peer_to_json(p: &Peer) -> Value {
    Value::Object(vec![
        ("deviceId".into(), Value::str(p.device_id.clone())),
        ("deviceName".into(), Value::str(p.device_name.clone())),
        ("platform".into(), Value::str(p.platform.clone())),
        (
            "certFingerprint".into(),
            Value::str(p.cert_fingerprint.clone()),
        ),
        ("token".into(), Value::str(p.token.clone())),
        ("deviceModel".into(), Value::str(p.device_model.clone())),
        ("isSelfDevice".into(), Value::Bool(p.is_self_device)),
        ("lastHost".into(), opt_value(&p.last_host)),
        ("lastPort".into(), opt_i64_value(&p.last_port)),
        ("pairedAtMs".into(), Value::int(p.paired_at_ms)),
        ("lastSeenMs".into(), opt_i64_value(&p.last_seen_ms)),
        ("myAppliedSeq".into(), Value::int(p.my_applied_seq)),
        ("peerAppliedSeq".into(), Value::int(p.peer_applied_seq)),
        ("peerEpoch".into(), Value::int(p.peer_epoch)),
        (
            "certDerBase64".into(),
            Value::str(p.cert_der_base64.clone()),
        ),
    ])
}

fn peer_from_json(v: &Value) -> Result<Peer> {
    if !v.is_object() {
        return Err(arg_err());
    }
    Ok(Peer {
        device_id: req_str(v, "deviceId")?.to_string(),
        device_name: opt_str(v, "deviceName").unwrap_or("").to_string(),
        platform: opt_str(v, "platform").unwrap_or("").to_string(),
        cert_fingerprint: opt_str(v, "certFingerprint").unwrap_or("").to_string(),
        token: opt_str(v, "token").unwrap_or("").to_string(),
        device_model: opt_str(v, "deviceModel").unwrap_or("").to_string(),
        is_self_device: opt_bool(v, "isSelfDevice"),
        last_host: opt_str(v, "lastHost").map(|s| s.to_string()),
        last_port: v.get("lastPort").and_then(|x| x.as_i64()),
        paired_at_ms: opt_i64(v, "pairedAtMs", 0),
        last_seen_ms: v.get("lastSeenMs").and_then(|x| x.as_i64()),
        my_applied_seq: opt_i64(v, "myAppliedSeq", 0),
        peer_applied_seq: opt_i64(v, "peerAppliedSeq", 0),
        peer_epoch: opt_i64(v, "peerEpoch", 0),
        cert_der_base64: opt_str(v, "certDerBase64").unwrap_or("").to_string(),
    })
}

pub(crate) fn message_to_json(m: &Message) -> Value {
    Value::Object(vec![
        ("msgId".into(), Value::str(m.msg_id.clone())),
        ("convId".into(), Value::str(m.conv_id.clone())),
        ("senderId".into(), Value::str(m.sender_id.clone())),
        ("lamport".into(), Value::int(m.lamport)),
        ("createdAtMs".into(), Value::int(m.created_at_ms)),
        ("kind".into(), Value::int(m.kind)),
        ("text".into(), Value::str(m.text.clone())),
        ("fileId".into(), opt_value(&m.file_id)),
        ("fileName".into(), opt_value(&m.file_name)),
        ("fileSize".into(), opt_i64_value(&m.file_size)),
        ("fileSha256".into(), opt_value(&m.file_sha256)),
        ("filePath".into(), opt_value(&m.file_path)),
        ("fileState".into(), Value::int(m.file_state)),
        ("durationMs".into(), Value::int(m.duration_ms)),
        ("read".into(), Value::Bool(m.read)),
        (
            "reactions".into(),
            Value::Object(
                m.reactions
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::str(v.clone())))
                    .collect(),
            ),
        ),
        ("sendState".into(), Value::int(m.send_state)),
        ("entities".into(), Value::str(m.entities.clone())),
        ("expireAfterSec".into(), Value::int(m.expire_after_sec)),
        ("albumId".into(), Value::str(m.album_id.clone())),
        ("spoiler".into(), Value::Bool(m.spoiler)),
        ("edited".into(), Value::Bool(m.edited)),
    ])
}

fn message_from_json(v: &Value) -> Result<Message> {
    if !v.is_object() {
        return Err(arg_err());
    }
    let reactions = match v.get("reactions") {
        Some(Value::Object(pairs)) => pairs
            .iter()
            .map(|(k, val)| {
                (
                    k.clone(),
                    val.as_str().map(|s| s.to_string()).unwrap_or_default(),
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(Message {
        msg_id: req_str(v, "msgId")?.to_string(),
        conv_id: req_str(v, "convId")?.to_string(),
        sender_id: req_str(v, "senderId")?.to_string(),
        lamport: req_i64(v, "lamport")?,
        created_at_ms: req_i64(v, "createdAtMs")?,
        kind: req_i64(v, "kind")?,
        text: opt_str(v, "text").unwrap_or("").to_string(),
        file_id: opt_str(v, "fileId").map(|s| s.to_string()),
        file_name: opt_str(v, "fileName").map(|s| s.to_string()),
        file_size: v.get("fileSize").and_then(|x| x.as_i64()),
        file_sha256: opt_str(v, "fileSha256").map(|s| s.to_string()),
        file_path: opt_str(v, "filePath").map(|s| s.to_string()),
        file_state: opt_i64(v, "fileState", 0),
        duration_ms: opt_i64(v, "durationMs", 0),
        read: opt_bool(v, "read"),
        reactions,
        send_state: opt_i64(v, "sendState", 0),
        entities: opt_str(v, "entities").unwrap_or("").to_string(),
        expire_after_sec: opt_i64(v, "expireAfterSec", 0),
        album_id: opt_str(v, "albumId").unwrap_or("").to_string(),
        spoiler: opt_bool(v, "spoiler"),
        edited: opt_bool(v, "edited"),
    })
}

fn op_to_json(op: &Op) -> Value {
    Value::Object(vec![
        ("seq".into(), Value::int(op.seq)),
        ("peerId".into(), Value::str(op.peer_id.clone())),
        ("type".into(), Value::str(op.op_type.clone())),
        (
            "payloadBase64".into(),
            Value::str(base64_encode(&op.payload)),
        ),
    ])
}

pub(crate) fn group_to_json(g: &Group) -> Value {
    Value::Object(vec![
        ("id".into(), Value::str(g.id.clone())),
        ("name".into(), Value::str(g.name.clone())),
        ("createdAtMs".into(), Value::int(g.created_at_ms)),
        (
            "memberIds".into(),
            Value::Array(g.member_ids.iter().cloned().map(Value::str).collect()),
        ),
    ])
}

pub(crate) fn group_from_json(v: &Value) -> Result<Group> {
    if !v.is_object() {
        return Err(arg_err());
    }
    Ok(Group {
        id: req_str(v, "id")?.to_string(),
        name: opt_str(v, "name").unwrap_or("").to_string(),
        created_at_ms: opt_i64(v, "createdAtMs", 0),
        member_ids: str_array(v, "memberIds")?,
    })
}

fn summary_to_json(s: &ConvSummary) -> Value {
    Value::Object(vec![
        ("convId".into(), Value::str(s.conv_id.clone())),
        ("kind".into(), Value::int(s.kind)),
        ("text".into(), Value::str(s.text.clone())),
        ("fileName".into(), opt_value(&s.file_name)),
        ("atMs".into(), Value::int(s.at_ms)),
        ("senderId".into(), Value::str(s.sender_id.clone())),
        ("unread".into(), Value::int(s.unread)),
    ])
}

fn peers_json(peers: Vec<Peer>) -> Value {
    Value::Array(peers.iter().map(peer_to_json).collect())
}

fn messages_json(messages: Vec<Message>) -> Value {
    Value::Array(messages.iter().map(message_to_json).collect())
}

pub(crate) fn dispatch(store: &Store, request: &str) -> Result<Value> {
    let req = json::parse(request)?;
    let method = req_str(&req, "method")?;
    let null = Value::Null;
    Ok(match method {
        // peers
        "upsertPeer" => {
            let peer = peer_from_json(req.get("peer").ok_or_else(arg_err)?)?;
            store.upsert_peer(&peer)?;
            null
        }
        "getPeer" => match store.get_peer(req_str(&req, "deviceId")?)? {
            Some(p) => peer_to_json(&p),
            None => null,
        },
        "allPeers" => peers_json(store.all_peers()?),
        "selfPeers" => peers_json(store.self_peers()?),
        "removePeer" => {
            store.remove_peer(req_str(&req, "deviceId")?)?;
            null
        }
        "setSelfDevice" => {
            store.set_self_device(req_str(&req, "deviceId")?, opt_bool(&req, "isSelf"))?;
            null
        }
        "isSelfDevice" => Value::Bool(store.is_self_device(req_str(&req, "deviceId")?)?),
        "updatePeerSeen" => {
            store.update_peer_seen(
                req_str(&req, "deviceId")?,
                req_str(&req, "host")?,
                req_i64(&req, "port")?,
                req_i64(&req, "atMs")?,
            )?;
            null
        }
        "updatePeerName" => {
            store.update_peer_name(req_str(&req, "deviceId")?, req_str(&req, "name")?)?;
            null
        }
        "setMyAppliedSeq" => {
            store.set_my_applied_seq(req_str(&req, "deviceId")?, req_i64(&req, "seq")?)?;
            null
        }
        "setPeerAppliedSeq" => {
            store.set_peer_applied_seq(req_str(&req, "deviceId")?, req_i64(&req, "seq")?)?;
            null
        }
        "setPeerEpoch" => {
            store.set_peer_epoch(req_str(&req, "deviceId")?, req_i64(&req, "epoch")?)?;
            null
        }
        "maxIssuedSeq" => Value::int(store.max_issued_seq(req_str(&req, "deviceId")?)?),
        "clampPeerCursor" => Value::int(
            store.clamp_peer_cursor(req_str(&req, "deviceId")?, req_i64(&req, "cursor")?)?,
        ),
        // conversations / messages
        "ensureConversation" => {
            store.ensure_conversation(req_str(&req, "convId")?, req_str(&req, "peerId")?)?;
            null
        }
        "insertMessage" => {
            let m = message_from_json(req.get("message").ok_or_else(arg_err)?)?;
            Value::Bool(store.insert_message(&m)?)
        }
        "getMessage" => match store.get_message(req_str(&req, "msgId")?)? {
            Some(m) => message_to_json(&m),
            None => null,
        },
        "updateMessageText" => Value::Bool(store.update_message_text(
            req_str(&req, "msgId")?,
            req_str(&req, "text")?,
            opt_str(&req, "entities").unwrap_or(""),
        )?),
        "listFileMessages" => messages_json(store.list_file_messages(opt_i64(&req, "limit", 500))?),
        "listMediaMessages" => messages_json(
            store.list_media_messages(req_str(&req, "convId")?, opt_i64(&req, "limit", 500))?,
        ),
        "fileStorageStats" => {
            let (count, bytes) = store.file_storage_stats()?;
            Value::Object(vec![
                ("count".into(), Value::int(count)),
                ("bytes".into(), Value::int(bytes)),
            ])
        }
        "listMessages" => {
            let before = match req.get("before") {
                Some(b) if b.is_object() => Some((
                    req_i64(b, "lamport")?,
                    req_i64(b, "createdAtMs")?,
                    req_str(b, "msgId")?.to_string(),
                )),
                _ => None,
            };
            let before_ref = before.as_ref().map(|(l, c, id)| (*l, *c, id.as_str()));
            messages_json(store.list_messages(
                req_str(&req, "convId")?,
                opt_i64(&req, "limit", 200),
                before_ref,
                req.get("beforeLamport").and_then(|x| x.as_i64()),
            )?)
        }
        "deleteMessages" => {
            store.delete_messages(req_str(&req, "convId")?, &str_array(&req, "msgIds")?)?;
            null
        }
        "clearConversation" => {
            store.clear_conversation(
                req_str(&req, "convId")?,
                opt_bool(&req, "removeConversation"),
            )?;
            null
        }
        "deleteConversation" => messages_json(
            store
                .delete_conversation(req_str(&req, "convId")?, opt_bool(&req, "purgeTombstones"))?,
        ),
        "purgeTombstones" => {
            store.purge_tombstones(req_str(&req, "convId")?)?;
            null
        }
        "updateFileState" => {
            store.update_file_state(
                req_str(&req, "msgId")?,
                req_i64(&req, "state")?,
                opt_str(&req, "filePath"),
            )?;
            null
        }
        "messagesWithFileState" => {
            messages_json(store.messages_with_file_state(req_i64(&req, "state")?)?)
        }
        "setSendState" => {
            store.set_send_state(req_str(&req, "msgId")?, req_i64(&req, "state")?)?;
            null
        }
        "nextLamport" => Value::int(store.next_lamport(req_str(&req, "convId")?)?),
        "observeLamport" => {
            store.observe_lamport(req_str(&req, "convId")?, req_i64(&req, "lamport")?)?;
            null
        }
        "unreadIncoming" => Value::Array(
            store
                .unread_incoming(req_str(&req, "convId")?, req_str(&req, "myDeviceId")?)?
                .into_iter()
                .map(Value::str)
                .collect(),
        ),
        "markRead" => {
            Value::int(store.mark_read(&str_array(&req, "msgIds")?, &str_array(&req, "authors")?)?)
        }
        "markReadByIds" => Value::int(store.mark_read_by_ids(&str_array(&req, "msgIds")?)?),
        "updateReaction" => {
            store.update_reaction(
                req_str(&req, "msgId")?,
                req_str(&req, "deviceId")?,
                opt_str(&req, "emoji").unwrap_or(""),
            )?;
            null
        }
        "searchMessages" => messages_json(
            store.search_messages(req_str(&req, "query")?, opt_i64(&req, "limit", 200))?,
        ),
        "findMessageByFileId" => match store
            .find_message_by_file_id(req_str(&req, "fileId")?, opt_str(&req, "senderId"))?
        {
            Some(m) => message_to_json(&m),
            None => null,
        },
        "conversationSummaries" => Value::Array(
            store
                .conversation_summaries(req_str(&req, "myDeviceId")?)?
                .iter()
                .map(summary_to_json)
                .collect(),
        ),
        // ops
        "appendOp" => {
            let payload = base64_decode(opt_str(&req, "payloadBase64").unwrap_or(""))?;
            Value::int(store.append_op(
                req_str(&req, "peerId")?,
                req_str(&req, "type")?,
                &payload,
            )?)
        }
        "opsSince" => Value::Array(
            store
                .ops_since(req_str(&req, "peerId")?, req_i64(&req, "seq")?)?
                .iter()
                .map(op_to_json)
                .collect(),
        ),
        "compactOps" => {
            store.compact_ops(req_str(&req, "peerId")?, req_i64(&req, "ackedSeq")?)?;
            null
        }
        // groups
        "insertGroup" => {
            let g = group_from_json(req.get("group").ok_or_else(arg_err)?)?;
            store.insert_group(&g)?;
            null
        }
        "allGroups" => Value::Array(store.all_groups()?.iter().map(group_to_json).collect()),
        "getGroup" => match store.get_group(req_str(&req, "groupId")?)? {
            Some(g) => group_to_json(&g),
            None => null,
        },
        "deleteGroup" => {
            store.delete_group(req_str(&req, "groupId")?, opt_bool(&req, "keepMessages"))?;
            null
        }
        "groupRecipients" => Value::Array(
            store
                .group_recipients(req_str(&req, "groupId")?)?
                .into_iter()
                .map(Value::str)
                .collect(),
        ),
        "removeFromAllGroups" => {
            store.remove_from_all_groups(req_str(&req, "deviceId")?)?;
            null
        }
        // unpair outbox
        "queueUnpairNotice" => {
            let peer = peer_from_json(req.get("peer").ok_or_else(arg_err)?)?;
            store.queue_unpair_notice(&peer)?;
            null
        }
        "unpairOutbox" => peers_json(store.unpair_outbox()?),
        "clearUnpairNotice" => {
            store.clear_unpair_notice(req_str(&req, "deviceId")?)?;
            null
        }
        "updateUnpairHost" => {
            store.update_unpair_host(
                req_str(&req, "deviceId")?,
                req_str(&req, "host")?,
                req_i64(&req, "port")?,
            )?;
            null
        }
        // id helpers
        "convIdFor" => Value::str(Store::conv_id_for(req_str(&req, "a")?, req_str(&req, "b")?)),
        "groupConvId" => Value::str(Group::conv_id_of(req_str(&req, "groupId")?)),
        _ => return Err(Error::Arg("unknown store method")),
    })
}
