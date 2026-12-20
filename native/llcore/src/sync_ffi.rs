//! C ABI 增补(阶段 4):sync 引擎句柄 + JSON 方法分发。
//!
//! 引擎为 sans-IO:传输层把收到的信封字节(base64)经 handleIncoming
//! 交给引擎,引擎产出 outcome JSON:
//!   {"outgoing":[{"peerId","envelopeBase64","mailboxSafe"}],
//!    "events":[{"type":...}], "message": message|null, "ok": bool|null}
//! 传输层负责把 outgoing 投到活链路(mailboxSafe 的可同时落离线邮箱),
//! events 交 UI/传输层处理。链路上下线经 linkUp/linkDown 告知。
//!
//! 与 store_call 相同:探长(ERR_BUFFER)后以逐字节相同 request 连续
//! 重试只回放缓存结果,不重复执行副作用。

use std::ffi::c_void;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;

use crate::error::{Error, Result, LLCORE_ERR_ARG, LLCORE_ERR_BUFFER, LLCORE_OK};
use crate::json::{self, Value};
use crate::proto::{ChatMessage, ProfileUpdate};
use crate::store_ffi::{group_from_json, message_to_json, store_arc};
use crate::sync::{Event, Outcome, SendOptions, SyncEngine};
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

struct Handle {
    engine: SyncEngine,
    pending: std::sync::Mutex<Option<(String, Vec<u8>)>>,
}

/// # Safety
/// handle 须为 llcore_sync_create 产出且未关闭。
unsafe fn handle_ref<'a>(handle: *mut c_void) -> Option<&'a Handle> {
    if handle.is_null() {
        return None;
    }
    Some(&*(handle as *const Handle))
}

/// 创建 sync 引擎:复用 llcore_store_open 的 store 句柄(同一连接),
/// device_id 为本机设备 ID。store 句柄须在 sync 句柄关闭后才关闭
/// (内部 Arc 共享,实际顺序不敏感)。
///
/// # Safety
/// store_handle 有效,device_id 可读,out_handle 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_sync_create(
    store_handle: *mut c_void,
    device_id: *const u8,
    device_id_len: usize,
    out_handle: *mut *mut c_void,
) -> c_int {
    guard(|| {
        let (Some(store), Some(device_id)) =
            (store_arc(store_handle), text(device_id, device_id_len))
        else {
            return LLCORE_ERR_ARG;
        };
        if out_handle.is_null() || device_id.is_empty() {
            return LLCORE_ERR_ARG;
        }
        let h = Handle {
            engine: SyncEngine::new(store, device_id.to_string()),
            pending: std::sync::Mutex::new(None),
        };
        *out_handle = Box::into_raw(Box::new(h)) as *mut c_void;
        LLCORE_OK
    })
}

/// 关闭 sync 引擎并释放句柄。NULL 无操作。
///
/// # Safety
/// handle 须为 llcore_sync_create 产出且未关闭。
#[no_mangle]
pub unsafe extern "C" fn llcore_sync_close(handle: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() {
            drop(Box::from_raw(handle as *mut Handle));
        }
    }));
}

/// sync 方法分发:request JSON {"method":"...", ...},结果 outcome JSON
/// 写变长输出三元组。探长重试约定同 llcore_store_call。
///
/// # Safety
/// handle 有效,request 可读,out 可写 out_cap 字节,out_len 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_sync_call(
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
        let mut pending = h.pending.lock().unwrap_or_else(|e| e.into_inner());
        let data = match pending.as_ref() {
            Some((cached_req, cached)) if cached_req == req => cached.clone(),
            _ => {
                *pending = None;
                match dispatch(&h.engine, req) {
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
    Error::Arg("missing or invalid sync call field")
}

fn req_str<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key).and_then(|x| x.as_str()).ok_or_else(arg_err)
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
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

fn opt_str_array(v: &Value, key: &str) -> Vec<String> {
    str_array(v, key).unwrap_or_default()
}

fn send_opts(v: &Value) -> SendOptions {
    SendOptions {
        msg_id: opt_str(v, "msgId").map(|s| s.to_string()),
        created_at_ms: v.get("createdAtMs").and_then(|x| x.as_i64()),
    }
}

fn chat_from_json(v: &Value) -> Result<ChatMessage> {
    if !v.is_object() {
        return Err(arg_err());
    }
    Ok(ChatMessage {
        msg_id: req_str(v, "msgId")?.to_string(),
        op_seq: opt_i64(v, "opSeq", 0),
        lamport: opt_i64(v, "lamport", 0),
        created_at_ms: opt_i64(v, "createdAtMs", 0),
        kind: opt_i64(v, "kind", 0) as i32,
        text: opt_str(v, "text").unwrap_or("").to_string(),
        file_id: opt_str(v, "fileId").unwrap_or("").to_string(),
        file_name: opt_str(v, "fileName").unwrap_or("").to_string(),
        file_size: opt_i64(v, "fileSize", 0),
        file_sha256: opt_str(v, "fileSha256").unwrap_or("").to_string(),
        conv_peer: opt_str(v, "convPeer").unwrap_or("").to_string(),
        sender: opt_str(v, "sender").unwrap_or("").to_string(),
        group_id: opt_str(v, "groupId").unwrap_or("").to_string(),
        duration_ms: opt_i64(v, "durationMs", 0) as i32,
        read: opt_bool(v, "read"),
        entities: opt_str(v, "entities").unwrap_or("").to_string(),
        expire_after_sec: opt_i64(v, "expireAfterSec", 0) as i32,
        album_id: opt_str(v, "albumId").unwrap_or("").to_string(),
        spoiler: opt_bool(v, "spoiler"),
        edited: opt_bool(v, "edited"),
        present: (1u64 << 21) - 2, // JSON 显式字段 1..=20
        unknown: Vec::new(),
    })
}

pub(crate) fn event_to_json(e: &Event) -> Value {
    let obj = |pairs: Vec<(&str, Value)>| {
        Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    };
    let s = |x: &str| Value::str(x.to_string());
    let ids = |v: &[String]| Value::Array(v.iter().cloned().map(Value::str).collect());
    match e {
        Event::MessageAdded { peer_id, message } => obj(vec![
            ("type", s("messageAdded")),
            ("peerId", s(peer_id)),
            ("message", message_to_json(message)),
        ]),
        Event::MessagesDeleted {
            peer_id,
            msg_ids,
            clear_all,
        } => obj(vec![
            ("type", s("messagesDeleted")),
            ("peerId", s(peer_id)),
            ("msgIds", ids(msg_ids)),
            ("clearAll", Value::Bool(*clear_all)),
        ]),
        Event::ClipboardReceived { peer_id, text } => obj(vec![
            ("type", s("clipboardReceived")),
            ("peerId", s(peer_id)),
            ("text", s(text)),
        ]),
        Event::PeerStatusChanged { peer_id, online } => obj(vec![
            ("type", s("peerStatusChanged")),
            ("peerId", s(peer_id)),
            ("online", Value::Bool(*online)),
        ]),
        Event::FileMessageArrived { peer_id, message } => obj(vec![
            ("type", s("fileMessageArrived")),
            ("peerId", s(peer_id)),
            ("message", message_to_json(message)),
        ]),
        Event::FileCancelled { peer_id, file_id } => obj(vec![
            ("type", s("fileCancelled")),
            ("peerId", s(peer_id)),
            ("fileId", s(file_id)),
        ]),
        Event::FileFetchRequested {
            peer_id,
            file_id,
            offset,
            attempt,
        } => obj(vec![
            ("type", s("fileFetchRequested")),
            ("peerId", s(peer_id)),
            ("fileId", s(file_id)),
            ("offset", Value::int(*offset)),
            ("attempt", Value::int(*attempt as i64)),
        ]),
        Event::FileDataReceived { peer_id, data } => obj(vec![
            ("type", s("fileDataReceived")),
            ("peerId", s(peer_id)),
            ("fileId", s(&data.file_id)),
            ("offset", Value::int(data.offset)),
            ("dataBase64", s(&base64_encode(&data.data))),
            ("last", Value::Bool(data.last)),
            ("attempt", Value::int(data.attempt as i64)),
        ]),
        Event::FileDataAcked {
            peer_id,
            file_id,
            acked_offset,
        } => obj(vec![
            ("type", s("fileDataAcked")),
            ("peerId", s(peer_id)),
            ("fileId", s(file_id)),
            ("ackedOffset", Value::int(*acked_offset)),
        ]),
        Event::CallOfferReceived { peer_id, offer } => obj(vec![
            ("type", s("callOfferReceived")),
            ("peerId", s(peer_id)),
            ("callId", s(&offer.call_id)),
            ("sdp", s(&offer.sdp)),
            ("video", Value::Bool(offer.video)),
        ]),
        Event::CallAnswerReceived { peer_id, answer } => obj(vec![
            ("type", s("callAnswerReceived")),
            ("peerId", s(peer_id)),
            ("callId", s(&answer.call_id)),
            ("sdp", s(&answer.sdp)),
            ("accepted", Value::Bool(answer.accepted)),
        ]),
        Event::CallCandidateReceived { peer_id, candidate } => obj(vec![
            ("type", s("callCandidateReceived")),
            ("peerId", s(peer_id)),
            ("callId", s(&candidate.call_id)),
            ("candidate", s(&candidate.candidate)),
            ("sdpMid", s(&candidate.sdp_mid)),
            (
                "sdpMLineIndex",
                Value::int(candidate.sdp_mline_index as i64),
            ),
        ]),
        Event::CallEndReceived { peer_id, end } => obj(vec![
            ("type", s("callEndReceived")),
            ("peerId", s(peer_id)),
            ("callId", s(&end.call_id)),
            ("reason", s(&end.reason)),
        ]),
        Event::GroupSynced { group_id } => {
            obj(vec![("type", s("groupSynced")), ("groupId", s(group_id))])
        }
        Event::ReceiptsUpdated { conv_key, msg_ids } => obj(vec![
            ("type", s("receiptsUpdated")),
            ("convKey", s(conv_key)),
            ("msgIds", ids(msg_ids)),
        ]),
        Event::ReactionsChanged { conv_key, msg_id } => obj(vec![
            ("type", s("reactionsChanged")),
            ("convKey", s(conv_key)),
            ("msgId", s(msg_id)),
        ]),
        Event::MessageStateChanged { msg_id } => obj(vec![
            ("type", s("messageStateChanged")),
            ("msgId", s(msg_id)),
        ]),
        Event::ProfileReceived { peer_id, profile } => obj(vec![
            ("type", s("profileReceived")),
            ("peerId", s(peer_id)),
            ("deviceName", s(&profile.device_name)),
            ("avatarPngBase64", s(&base64_encode(&profile.avatar_png))),
        ]),
        Event::GroupAvatarReceived {
            group_id,
            avatar_png,
        } => obj(vec![
            ("type", s("groupAvatarReceived")),
            ("groupId", s(group_id)),
            ("avatarPngBase64", s(&base64_encode(avatar_png))),
        ]),
        Event::UnpairNoticeReceived { peer_id } => obj(vec![
            ("type", s("unpairNoticeReceived")),
            ("peerId", s(peer_id)),
        ]),
        Event::DirectSignalReceived { peer_id, data } => obj(vec![
            ("type", s("directSignalReceived")),
            ("peerId", s(peer_id)),
            (
                "payload",
                std::str::from_utf8(data)
                    .ok()
                    .and_then(|text| crate::json::parse(text).ok())
                    .unwrap_or(Value::Null),
            ),
            ("dataBase64", s(&base64_encode(data))),
        ]),
    }
}

fn outcome_to_json(out: &Outcome) -> Value {
    Value::Object(vec![
        (
            "outgoing".into(),
            Value::Array(
                out.outgoing
                    .iter()
                    .map(|o| {
                        Value::Object(vec![
                            ("peerId".into(), Value::str(o.peer_id.clone())),
                            (
                                "envelopeBase64".into(),
                                Value::str(base64_encode(&o.envelope.encode())),
                            ),
                            ("mailboxSafe".into(), Value::Bool(o.mailbox_safe)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "events".into(),
            Value::Array(out.events.iter().map(event_to_json).collect()),
        ),
        (
            "message".into(),
            match &out.message {
                Some(m) => message_to_json(m),
                None => Value::Null,
            },
        ),
        (
            "ok".into(),
            match out.ok {
                Some(b) => Value::Bool(b),
                None => Value::Null,
            },
        ),
    ])
}

pub(crate) fn dispatch(engine: &SyncEngine, request: &str) -> Result<Value> {
    let v = json::parse(request)?;
    let method = req_str(&v, "method")?;
    let outcome = match method {
        "setProfile" => {
            let profile = match v.get("profile") {
                Some(Value::Null) | None => None,
                Some(p) => Some(ProfileUpdate {
                    device_name: opt_str(p, "deviceName").unwrap_or("").to_string(),
                    avatar_png: match opt_str(p, "avatarPngBase64") {
                        Some(b64) if !b64.is_empty() => base64_decode(b64)?,
                        _ => Vec::new(),
                    },
                    op_seq: 0,
                    present: (1u64 << 1) | (1u64 << 2),
                    unknown: Vec::new(),
                }),
            };
            engine.set_profile(profile);
            Outcome::default()
        }
        "setRendezvousConnected" => {
            engine.set_rendezvous_connected(opt_bool(&v, "connected"));
            Outcome::default()
        }
        "linkUp" => engine.link_up(req_str(&v, "peerId")?)?,
        "linkDown" => engine.link_down(req_str(&v, "peerId")?)?,
        "isOnline" => {
            return Ok(Value::Object(vec![(
                "online".into(),
                Value::Bool(engine.is_online(req_str(&v, "peerId")?)),
            )]));
        }
        "linkKind" => {
            return Ok(Value::Object(vec![(
                "kind".into(),
                Value::str(engine.link_kind(req_str(&v, "peerId")?)),
            )]));
        }
        "buildHello" => {
            let env = engine.build_hello(req_str(&v, "peerId")?)?;
            return Ok(Value::Object(vec![(
                "envelopeBase64".into(),
                Value::str(base64_encode(&env.encode())),
            )]));
        }
        "sendText" => engine.send_text(
            req_str(&v, "peerId")?,
            req_str(&v, "text")?,
            opt_str(&v, "entities").unwrap_or(""),
            opt_i64(&v, "expireAfterSec", 0) as i32,
            &send_opts(&v),
        )?,
        "commitFileMessage" => {
            let chat = chat_from_json(v.get("chat").ok_or_else(arg_err)?)?;
            engine.commit_file_message(req_str(&v, "peerId")?, &chat, &send_opts(&v))?
        }
        "sendGroupText" => engine.send_group_text(
            req_str(&v, "groupId")?,
            req_str(&v, "text")?,
            opt_str(&v, "entities").unwrap_or(""),
            opt_i64(&v, "expireAfterSec", 0) as i32,
            &send_opts(&v),
        )?,
        "commitGroupFileMessage" => {
            let chat = chat_from_json(v.get("chat").ok_or_else(arg_err)?)?;
            engine.commit_group_file_message(req_str(&v, "groupId")?, &chat, &send_opts(&v))?
        }
        "deleteMessages" => engine.delete_messages(
            req_str(&v, "peerId")?,
            &str_array(&v, "msgIds")?,
            opt_bool(&v, "clearAll"),
        )?,
        "deleteGroupMessages" => engine.delete_group_messages(
            req_str(&v, "groupId")?,
            &str_array(&v, "msgIds")?,
            opt_bool(&v, "clearAll"),
        )?,
        "editMessage" => engine.edit_message(
            req_str(&v, "msgId")?,
            req_str(&v, "text")?,
            opt_str(&v, "entities").unwrap_or(""),
        )?,
        "repushMessage" => engine.repush_message(req_str(&v, "msgId")?)?,
        "markFailed" => engine.mark_failed(req_str(&v, "msgId")?)?,
        "markRead" => engine.mark_read(req_str(&v, "convKey")?)?,
        "setReaction" => engine.set_reaction(
            req_str(&v, "convKey")?,
            req_str(&v, "msgId")?,
            opt_str(&v, "emoji").unwrap_or(""),
        )?,
        "broadcastGroupSync" => {
            let group = group_from_json(v.get("group").ok_or_else(arg_err)?)?;
            let avatar = match opt_str(&v, "avatarPngBase64") {
                Some(b64) if !b64.is_empty() => base64_decode(b64)?,
                _ => Vec::new(),
            };
            engine.broadcast_group_sync(
                &group,
                &opt_str_array(&v, "extraTargets"),
                opt_bool(&v, "dissolve"),
                &avatar,
            )?
        }
        "broadcastProfile" => engine.broadcast_profile()?,
        "sendClipboard" => engine.send_clipboard(req_str(&v, "peerId")?, req_str(&v, "text")?)?,
        "sendGroupClipboard" => {
            engine.send_group_clipboard(req_str(&v, "groupId")?, req_str(&v, "text")?)?
        }
        "sendFileCancel" => {
            engine.send_file_cancel(req_str(&v, "peerId")?, req_str(&v, "fileId")?)?
        }
        "sendUnpairNotice" => engine.send_unpair_notice(req_str(&v, "peerId")?)?,
        "handleIncoming" => {
            let bytes = base64_decode(req_str(&v, "envelopeBase64")?)?;
            engine.handle_incoming_bytes(req_str(&v, "peerId")?, &bytes)?
        }
        "resetPeerSyncState" => {
            engine.reset_peer_sync_state(req_str(&v, "peerId")?);
            Outcome::default()
        }
        // 传输层直发信封(文件帧/通话等):payloadBase64 为已编码的
        // Envelope 字节,引擎只回 mailboxSafe 判定。
        "mailboxSafe" => {
            let bytes = base64_decode(req_str(&v, "envelopeBase64")?)?;
            let env = crate::proto::Envelope::decode(&bytes)?;
            return Ok(Value::Object(vec![(
                "mailboxSafe".into(),
                Value::Bool(crate::sync::mailbox_safe(&env)),
            )]));
        }
        _ => return Err(Error::Arg("unknown sync method")),
    };
    Ok(outcome_to_json(&outcome))
}
