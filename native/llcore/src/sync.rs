//! sync 同步引擎(阶段 4):与 Dart `core/lib/src/sync/sync_engine.dart`
//! 的协议状态机逐项对齐,线协议零变更。
//!
//! 形态为 sans-IO:引擎不持有 socket/stream。传输层(gRPC / WebRTC /
//! 离线邮箱)把收到的信封字节交给 [`SyncEngine::handle_incoming`],
//! 引擎返回 [`Outcome`]:要发出的信封(outgoing,含 mailbox_safe 标记
//! 供邮箱兜底判定)与要通知 UI/传输层的事件(events)。链路上下线由
//! 传输层经 link_up/link_down 告知,用于发送状态三态
//! (sending/queued/delivered)与建链 Hello/资料互推。
//!
//! 一致性模型与 Dart 版一致:
//! - 本端变更先落库 + 追加 ops,再由传输层投递 outgoing;
//! - 对端不在线时 ops 留表,重连后按对方 Hello 游标补发(_replay);
//! - 所有 op 幂等(msg_id 主键/墓碑/删除可重入),双通道重复无害;
//! - 游标只按连续前缀推进,空洞主动发 Hello 请对端补洞;
//! - epoch 变化清零双向游标全量重放;超界游标整体不采信;
//! - 入向授权失败丢弃业务但推进游标,防毒丸卡死后续 op。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::proto::{
    ChatDeleted, ChatMessage, ClipboardSync, Envelope, FileCancel, GroupSync, Heartbeat, Hello,
    Noop, Payload, ProfileUpdate, ReactionUpdate, ReadReceipt, SyncAck, UnpairNotice,
};
use crate::store::{now_ms, Group, Message, Op, Store};

/// 要经传输层发出的信封。mailbox_safe=true 表示幂等族且尺寸可控,
/// 可同时落离线邮箱兜底(与 Dart _mailboxSafe 同口径)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub peer_id: String,
    pub envelope: Envelope,
    pub mailbox_safe: bool,
}

/// 引擎事件(UI 与传输层共用),与 Dart EngineEvent 一一对应;
/// 另有 ProfileReceived/GroupAvatarReceived/UnpairNoticeReceived
/// 对应 Dart 的回调(onProfileUpdate/onGroupAvatar/onUnpairNotice),
/// sans-IO 下统一走事件流,由门面落盘/清库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    MessageAdded {
        peer_id: String,
        message: Message,
    },
    MessagesDeleted {
        peer_id: String,
        msg_ids: Vec<String>,
        clear_all: bool,
    },
    ClipboardReceived {
        peer_id: String,
        text: String,
    },
    PeerStatusChanged {
        peer_id: String,
        online: bool,
    },
    FileMessageArrived {
        peer_id: String,
        message: Message,
    },
    FileCancelled {
        peer_id: String,
        file_id: String,
    },
    FileFetchRequested {
        peer_id: String,
        file_id: String,
        offset: i64,
        attempt: u32,
    },
    FileDataReceived {
        peer_id: String,
        data: crate::proto::FileData,
    },
    FileDataAcked {
        peer_id: String,
        file_id: String,
        acked_offset: i64,
    },
    CallOfferReceived {
        peer_id: String,
        offer: crate::proto::CallOffer,
    },
    CallAnswerReceived {
        peer_id: String,
        answer: crate::proto::CallAnswer,
    },
    CallCandidateReceived {
        peer_id: String,
        candidate: crate::proto::CallCandidate,
    },
    CallEndReceived {
        peer_id: String,
        end: crate::proto::CallEnd,
    },
    GroupSynced {
        group_id: String,
    },
    ReceiptsUpdated {
        conv_key: String,
        msg_ids: Vec<String>,
    },
    ReactionsChanged {
        conv_key: String,
        msg_id: String,
    },
    MessageStateChanged {
        msg_id: String,
    },
    ProfileReceived {
        peer_id: String,
        profile: ProfileUpdate,
    },
    GroupAvatarReceived {
        group_id: String,
        avatar_png: Vec<u8>,
    },
    UnpairNoticeReceived {
        peer_id: String,
    },
    /// 直连信令(Envelope DirectSignal,载荷为 signal JSON
    /// 字节,与中转 signal 同形状):门面拦截转 remote/call
    /// 等状态机,不落库、不进离线邮箱。
    DirectSignalReceived {
        peer_id: String,
        data: Vec<u8>,
    },
}

/// 一次引擎调用的全部产出:待发信封 + 事件 +(发送类方法的)消息本体。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub outgoing: Vec<Outgoing>,
    pub events: Vec<Event>,
    pub message: Option<Message>,
    pub ok: Option<bool>,
}

impl Outcome {
    fn new() -> Outcome {
        Outcome::default()
    }
}

/// 发送可选项:测试/互通实测可固定 msg_id 与时间戳,生产留空随机/取时。
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    pub msg_id: Option<String>,
    pub created_at_ms: Option<i64>,
}

#[derive(Default)]
struct State {
    /// peerId → 已应用但尚未连续确认的对端 op 序号(空洞集合)。
    applied_ops: HashMap<String, HashSet<i64>>,
    /// peerId → {opSeq → msgId}:等对端游标 ACK 的发出消息。
    pending_acks: HashMap<String, HashMap<i64, String>>,
    /// 传输层告知的活链路集合(发送状态三态判定)。
    online: HashSet<String>,
    /// 本机资料(建链互推/广播用),门面注入。
    profile: Option<ProfileUpdate>,
    rendezvous_connected: bool,
}

pub struct SyncEngine {
    store: Arc<Store>,
    device_id: String,
    state: Mutex<State>,
}

fn uuid_v4() -> Result<String> {
    let mut b = [0u8; 16];
    if !llcrypto::random_bytes(&mut b) {
        return Err(Error::Io("random source failed".into()));
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = crate::util::hex_encode(&b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

/// 信封是否可安全进离线邮箱(幂等 + 尺寸可控),与 Dart 同口径。
pub fn mailbox_safe(env: &Envelope) -> bool {
    match &env.payload {
        Some(
            Payload::Chat(_)
            | Payload::ChatDeleted(_)
            | Payload::ReadReceipt(_)
            | Payload::Reaction(_)
            | Payload::GroupSync(_)
            | Payload::ProfileUpdate(_)
            | Payload::Clipboard(_),
        ) => env.encode().len() <= 128 * 1024,
        _ => false,
    }
}

impl SyncEngine {
    pub fn new(store: Arc<Store>, device_id: impl Into<String>) -> SyncEngine {
        let device_id = device_id.into();
        store.set_self_device_id(&device_id);
        SyncEngine {
            store,
            device_id,
            state: Mutex::new(State::default()),
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_online(&self, peer_id: &str) -> bool {
        self.lock().online.contains(peer_id)
    }

    /// 连接路径:direct(有活链路)/mailbox(中继已连)/offline。
    pub fn link_kind(&self, peer_id: &str) -> &'static str {
        let st = self.lock();
        if st.online.contains(peer_id) {
            "direct"
        } else if st.rendezvous_connected {
            "mailbox"
        } else {
            "offline"
        }
    }

    pub fn set_rendezvous_connected(&self, connected: bool) {
        self.lock().rendezvous_connected = connected;
    }

    /// 注入本机资料(名称+头像),建链时互推、broadcast_profile 广播。
    pub fn set_profile(&self, profile: Option<ProfileUpdate>) {
        self.lock().profile = profile;
    }

    fn envelope(&self, payload: Payload) -> Result<Envelope> {
        Ok(Envelope {
            id: uuid_v4()?,
            payload: Some(payload),
            present: present_mask(&[1]),
            unknown: Vec::new(),
        })
    }

    fn push(&self, out: &mut Outcome, peer_id: &str, payload: Payload) -> Result<()> {
        let env = self.envelope(payload)?;
        let safe = mailbox_safe(&env);
        out.outgoing.push(Outgoing {
            peer_id: peer_id.to_string(),
            envelope: env,
            mailbox_safe: safe,
        });
        Ok(())
    }

    /// 建链 Hello:告知对端我已应用到它的第几条 op + 本机 epoch。
    pub fn build_hello(&self, peer_id: &str) -> Result<Envelope> {
        let applied = self
            .store
            .get_peer(peer_id)?
            .map(|p| p.my_applied_seq)
            .unwrap_or(0);
        self.envelope(Payload::Hello(Hello {
            applied_peer_seq: applied,
            epoch: self.store.local_epoch()?,
            present: present_mask(&[1, 2]),
            unknown: Vec::new(),
        }))
    }

    /// 传输层告知链路建立:回 Hello 触发双向补发、互推资料、
    /// 在途消息 queued→sending。重复 link_up 仍回 Hello+资料
    /// (Dart 每条新 sink 都如此),状态事件只在离线→在线时发。
    pub fn link_up(&self, peer_id: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        let was_offline = {
            let mut st = self.lock();
            st.online.insert(peer_id.to_string())
        };
        let hello = self.build_hello(peer_id)?;
        out.outgoing.push(Outgoing {
            peer_id: peer_id.to_string(),
            envelope: hello,
            mailbox_safe: false,
        });
        if was_offline {
            self.mark_pending(
                peer_id,
                Message::SEND_QUEUED,
                Message::SEND_SENDING,
                &mut out,
            )?;
            out.events.push(Event::PeerStatusChanged {
                peer_id: peer_id.to_string(),
                online: true,
            });
        }
        let profile = self.lock().profile.clone();
        if let Some(profile) = profile {
            if self.store.get_peer(peer_id)?.is_some() {
                let seq = self
                    .store
                    .append_op(peer_id, Op::TYPE_PROFILE, &profile.encode())?;
                let mut wire = profile;
                wire.op_seq = seq;
                wire.present |= present_mask(&[3]);
                self.push(&mut out, peer_id, Payload::ProfileUpdate(wire))?;
            }
        }
        Ok(out)
    }

    /// 传输层告知链路断开:在途消息 sending→queued(待投递非失败)。
    pub fn link_down(&self, peer_id: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        let was_online = self.lock().online.remove(peer_id);
        if was_online {
            self.mark_pending(
                peer_id,
                Message::SEND_SENDING,
                Message::SEND_QUEUED,
                &mut out,
            )?;
            out.events.push(Event::PeerStatusChanged {
                peer_id: peer_id.to_string(),
                online: false,
            });
        }
        Ok(out)
    }

    fn track_pending(&self, peer_id: &str, seq: i64, msg_id: &str) {
        self.lock()
            .pending_acks
            .entry(peer_id.to_string())
            .or_default()
            .insert(seq, msg_id.to_string());
    }

    fn mark_pending(&self, peer_id: &str, from: i64, to: i64, out: &mut Outcome) -> Result<()> {
        let ids: Vec<String> = self
            .lock()
            .pending_acks
            .get(peer_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            if let Some(m) = self.store.get_message(&id)? {
                if m.send_state == from {
                    self.store.set_send_state(&id, to)?;
                    out.events.push(Event::MessageStateChanged { msg_id: id });
                }
            }
        }
        Ok(())
    }

    /// 对端游标推进:seq ≤ cursor 的挂起消息 → 已送达。
    fn mark_delivered(&self, peer_id: &str, cursor: i64, out: &mut Outcome) -> Result<()> {
        let done: Vec<String> = {
            let mut st = self.lock();
            let Some(pend) = st.pending_acks.get_mut(peer_id) else {
                return Ok(());
            };
            let done: Vec<String> = pend
                .iter()
                .filter(|(seq, _)| **seq <= cursor)
                .map(|(_, id)| id.clone())
                .collect();
            pend.retain(|seq, _| *seq > cursor);
            done
        };
        for id in done {
            self.store.set_send_state(&id, Message::SEND_OK)?;
            out.events.push(Event::MessageStateChanged { msg_id: id });
        }
        Ok(())
    }

    /// 标记发送失败(仅终态失败;离线补发永不判死)。
    pub fn mark_failed(&self, msg_id: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        self.store.set_send_state(msg_id, Message::SEND_FAILED)?;
        out.events.push(Event::MessageStateChanged {
            msg_id: msg_id.to_string(),
        });
        Ok(out)
    }

    fn chat_to_proto(&self, m: &Message) -> ChatMessage {
        ChatMessage {
            msg_id: m.msg_id.clone(),
            op_seq: 0,
            lamport: m.lamport,
            created_at_ms: m.created_at_ms,
            kind: m.kind as i32,
            text: m.text.clone(),
            file_id: m.file_id.clone().unwrap_or_default(),
            file_name: m.file_name.clone().unwrap_or_default(),
            file_size: m.file_size.unwrap_or(0),
            file_sha256: m.file_sha256.clone().unwrap_or_default(),
            conv_peer: String::new(),
            sender: String::new(),
            group_id: String::new(),
            duration_ms: m.duration_ms as i32,
            read: false,
            entities: m.entities.clone(),
            expire_after_sec: m.expire_after_sec as i32,
            album_id: m.album_id.clone(),
            spoiler: m.spoiler,
            edited: m.edited,
            // Dart _chatToProto 显式赋值字段(不含 convPeer/sender/groupId/read)。
            present: present_mask(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 14, 16, 17, 18, 19, 20]),
            unknown: Vec::new(),
        }
    }

    // ------------------------------------------------------------ 发送

    pub fn send_text(
        &self,
        peer_id: &str,
        text: &str,
        entities: &str,
        expire_after_sec: i32,
        opts: &SendOptions,
    ) -> Result<Outcome> {
        let conv_id = Store::conv_id_for(&self.device_id, peer_id);
        let msg = Message {
            msg_id: opts.msg_id.clone().map(Ok).unwrap_or_else(uuid_v4)?,
            conv_id,
            sender_id: self.device_id.clone(),
            kind: Message::KIND_TEXT,
            text: text.to_string(),
            entities: entities.to_string(),
            expire_after_sec: expire_after_sec as i64,
            ..Message::default()
        };
        self.commit_message(peer_id, msg, opts)
    }

    /// 记录一条文件消息(传输层调用,文件元数据已就绪)。
    pub fn commit_file_message(
        &self,
        peer_id: &str,
        file_msg: &ChatMessage,
        opts: &SendOptions,
    ) -> Result<Outcome> {
        let msg = Message {
            msg_id: file_msg.msg_id.clone(),
            conv_id: Store::conv_id_for(&self.device_id, peer_id),
            sender_id: self.device_id.clone(),
            kind: file_msg.kind as i64,
            text: file_msg.text.clone(),
            file_id: Some(file_msg.file_id.clone()),
            file_name: Some(file_msg.file_name.clone()),
            file_size: Some(file_msg.file_size),
            file_sha256: if file_msg.file_sha256.is_empty() {
                None
            } else {
                Some(file_msg.file_sha256.clone())
            },
            file_state: Message::FILE_STATE_PENDING,
            duration_ms: file_msg.duration_ms as i64,
            entities: file_msg.entities.clone(),
            expire_after_sec: file_msg.expire_after_sec as i64,
            album_id: file_msg.album_id.clone(),
            spoiler: file_msg.spoiler,
            ..Message::default()
        };
        self.commit_message(peer_id, msg, opts)
    }

    /// 消息落库 + op 记录 + 待投递信封(通用路径,与 Dart _commitMessage 同序)。
    fn commit_message(
        &self,
        peer_id: &str,
        mut msg: Message,
        opts: &SendOptions,
    ) -> Result<Outcome> {
        let mut out = Outcome::new();
        self.store.ensure_conversation(&msg.conv_id, peer_id)?;
        msg.lamport = self.store.next_lamport(&msg.conv_id)?;
        msg.created_at_ms = opts.created_at_ms.unwrap_or_else(now_ms);
        self.store.insert_message(&msg)?;
        // 三态:在线 sending;离线 queued(存储转发必然送达,不判死)。
        let state = if self.is_online(peer_id) {
            Message::SEND_SENDING
        } else {
            Message::SEND_QUEUED
        };
        self.store.set_send_state(&msg.msg_id, state)?;
        msg.send_state = state;
        let proto = self.chat_to_proto(&msg);
        let seq = self
            .store
            .append_op(peer_id, Op::TYPE_MSG, &proto.encode())?;
        self.track_pending(peer_id, seq, &msg.msg_id);
        let mut wire = proto;
        wire.op_seq = seq;
        self.push(&mut out, peer_id, Payload::Chat(wire))?;
        out.events.push(Event::MessageAdded {
            peer_id: peer_id.to_string(),
            message: msg.clone(),
        });
        self.mirror_chat(peer_id, &msg, &mut out)?;
        out.message = Some(msg);
        Ok(out)
    }

    /// 多设备镜像:发给 peer 的消息同步给"我的设备"(conv_peer 标记)。
    /// 每目标独立 seq 空间,payload 落库 op_seq=0,线上回填各自 seq。
    fn mirror_chat(&self, peer_id: &str, msg: &Message, out: &mut Outcome) -> Result<()> {
        let self_peers = self.store.self_peers()?;
        if self_peers.is_empty() {
            return Ok(());
        }
        let mut proto = self.chat_to_proto(msg);
        proto.conv_peer = peer_id.to_string();
        proto.sender = self.device_id.clone();
        proto.present |= present_mask(&[11, 12]);
        for self_peer in self_peers {
            if self_peer.device_id == peer_id {
                continue;
            }
            let seq = self
                .store
                .append_op(&self_peer.device_id, Op::TYPE_MSG, &proto.encode())?;
            let mut wire = proto.clone();
            wire.op_seq = seq;
            self.push(out, &self_peer.device_id, Payload::Chat(wire))?;
        }
        Ok(())
    }

    /// 重推一条自己发的消息(失败重发)。用真实新 op seq 重新入账。
    pub fn repush_message(&self, msg_id: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        let Some(m) = self.store.get_message(msg_id)? else {
            return Err(Error::Arg("message not found"));
        };
        self.store.set_send_state(msg_id, Message::SEND_SENDING)?;
        out.events.push(Event::MessageStateChanged {
            msg_id: msg_id.to_string(),
        });
        let proto = self.chat_to_proto(&m);
        if let Some(gid) = m.conv_id.strip_prefix("g:") {
            self.fan_out_group(gid, proto, &mut out)?;
        } else {
            let other = self.other_of_conv(&m.conv_id);
            let seq = self
                .store
                .append_op(&other, Op::TYPE_MSG, &proto.encode())?;
            self.track_pending(&other, seq, msg_id);
            let mut wire = proto;
            wire.op_seq = seq;
            self.push(&mut out, &other, Payload::Chat(wire))?;
        }
        out.message = Some(m);
        Ok(out)
    }

    fn other_of_conv(&self, conv_id: &str) -> String {
        let parts: Vec<&str> = conv_id.split(':').collect();
        if parts.len() > 1 && parts[0] == self.device_id {
            parts[parts.len() - 1].to_string()
        } else {
            parts[0].to_string()
        }
    }

    /// 编辑自己发的文本消息:本地更新 + edited 信封同步。
    pub fn edit_message(&self, msg_id: &str, new_text: &str, entities: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        if !self.store.update_message_text(msg_id, new_text, entities)? {
            out.ok = Some(false);
            return Ok(out);
        }
        let Some(mut m) = self.store.get_message(msg_id)? else {
            out.ok = Some(false);
            return Ok(out);
        };
        m.text = new_text.to_string();
        m.entities = entities.to_string();
        m.edited = true;
        out.events.push(Event::MessageStateChanged {
            msg_id: msg_id.to_string(),
        });
        let mut proto = self.chat_to_proto(&m);
        proto.edited = true;
        if let Some(gid) = m.conv_id.strip_prefix("g:").map(|s| s.to_string()) {
            self.fan_out_group(&gid, proto, &mut out)?;
        } else {
            let other = self.other_of_conv(&m.conv_id);
            let seq = self
                .store
                .append_op(&other, Op::TYPE_MSG, &proto.encode())?;
            let mut wire = proto;
            wire.op_seq = seq;
            self.push(&mut out, &other, Payload::Chat(wire))?;
            self.mirror_chat(&other, &m, &mut out)?;
        }
        out.ok = Some(true);
        out.message = Some(m);
        Ok(out)
    }

    /// 删除消息(墓碑):本端硬删除 + delete op,镜像给我的设备。
    pub fn delete_messages(
        &self,
        peer_id: &str,
        msg_ids: &[String],
        clear_all: bool,
    ) -> Result<Outcome> {
        let mut out = Outcome::new();
        self.do_delete(peer_id, peer_id, msg_ids, clear_all, &mut out)?;
        for self_peer in self.store.self_peers()? {
            if self_peer.device_id == peer_id {
                continue;
            }
            self.do_delete(&self_peer.device_id, peer_id, msg_ids, clear_all, &mut out)?;
        }
        Ok(out)
    }

    fn do_delete(
        &self,
        target_peer: &str,
        conv_peer: &str,
        msg_ids: &[String],
        clear_all: bool,
        out: &mut Outcome,
    ) -> Result<()> {
        let conv_id = Store::conv_id_for(&self.device_id, conv_peer);
        if clear_all {
            self.store.clear_conversation(&conv_id, false)?;
        } else {
            self.store.delete_messages(&conv_id, msg_ids)?;
        }
        // wire conv_peer:直发留空(接收方回退信封发送者),镜像填会话对方。
        // 落库 payload 与线上包带同一 wireConvPeer,离线重放才不落错会话。
        let wire_conv_peer = if target_peer == conv_peer {
            String::new()
        } else {
            conv_peer.to_string()
        };
        let deleted = ChatDeleted {
            op_seq: 0,
            msg_ids: msg_ids.to_vec(),
            clear_all,
            conv_peer: wire_conv_peer,
            group_id: String::new(),
            present: present_mask(&[2, 3, 4]),
            unknown: Vec::new(),
        };
        let seq = self
            .store
            .append_op(target_peer, Op::TYPE_DELETE, &deleted.encode())?;
        let mut wire = deleted;
        wire.op_seq = seq;
        self.push(out, target_peer, Payload::ChatDeleted(wire))?;
        out.events.push(Event::MessagesDeleted {
            peer_id: target_peer.to_string(),
            msg_ids: msg_ids.to_vec(),
            clear_all,
        });
        Ok(())
    }

    /// 剪贴板同步(瞬态,不落库不补发)。
    pub fn send_clipboard(&self, peer_id: &str, text: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        self.push(
            &mut out,
            peer_id,
            Payload::Clipboard(ClipboardSync {
                text: text.to_string(),
                at_ms: now_ms(),
                present: present_mask(&[1, 2]),
                unknown: Vec::new(),
            }),
        )?;
        Ok(out)
    }

    pub fn send_file_cancel(&self, peer_id: &str, file_id: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        self.push(
            &mut out,
            peer_id,
            Payload::FileCancel(FileCancel {
                file_id: file_id.to_string(),
                reason: String::new(),
                present: present_mask(&[1]),
                unknown: Vec::new(),
            }),
        )?;
        Ok(out)
    }

    /// 解绑通知(仅活链路;门面在链路恢复时触发)。
    pub fn send_unpair_notice(&self, peer_id: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        self.push(
            &mut out,
            peer_id,
            Payload::UnpairNotice(UnpairNotice {
                device_id: self.device_id.clone(),
                present: present_mask(&[1]),
                unknown: Vec::new(),
            }),
        )?;
        Ok(out)
    }

    /// 任意信封直发(传输层文件帧/通话信令等),返回 mailbox_safe 标记。
    pub fn wrap_outgoing(&self, peer_id: &str, payload: Payload) -> Result<Outgoing> {
        let env = self.envelope(payload)?;
        let safe = mailbox_safe(&env);
        Ok(Outgoing {
            peer_id: peer_id.to_string(),
            envelope: env,
            mailbox_safe: safe,
        })
    }

    // ------------------------------------------------------------ 群聊

    /// 群定义扇出(建群/改群/解散):全体成员 + 我的设备 + extra。
    pub fn broadcast_group_sync(
        &self,
        group: &Group,
        extra_targets: &[String],
        dissolve: bool,
        avatar_png: &[u8],
    ) -> Result<Outcome> {
        let mut out = Outcome::new();
        let mut targets: Vec<String> = Vec::new();
        let add = |id: &str, targets: &mut Vec<String>| {
            if !targets.iter().any(|t| t == id) {
                targets.push(id.to_string());
            }
        };
        for id in &group.member_ids {
            if id != &self.device_id && self.store.get_peer(id)?.is_some() {
                add(id, &mut targets);
            }
        }
        for s in self.store.self_peers()? {
            add(&s.device_id, &mut targets);
        }
        for id in extra_targets {
            if self.store.get_peer(id)?.is_some() {
                add(id, &mut targets);
            }
        }
        let avatar = if avatar_png.len() <= 96 * 1024 {
            avatar_png.to_vec()
        } else {
            Vec::new()
        };
        let def = GroupSync {
            group_id: group.id.clone(),
            name: group.name.clone(),
            member_ids: group.member_ids.clone(),
            created_at_ms: group.created_at_ms,
            dissolved: dissolve,
            avatar_png: avatar,
            op_seq: 0,
            present: present_mask(&[1, 2, 3, 4, 5, 6]),
            unknown: Vec::new(),
        };
        for target in targets {
            let seq = self
                .store
                .append_op(&target, Op::TYPE_GROUP, &def.encode())?;
            let mut wire = def.clone();
            wire.op_seq = seq;
            self.push(&mut out, &target, Payload::GroupSync(wire))?;
        }
        Ok(out)
    }

    pub fn send_group_clipboard(&self, group_id: &str, text: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        for member in self.store.group_recipients(group_id)? {
            let one = self.send_clipboard(&member, text)?;
            out.outgoing.extend(one.outgoing);
        }
        Ok(out)
    }

    pub fn send_group_text(
        &self,
        group_id: &str,
        text: &str,
        entities: &str,
        expire_after_sec: i32,
        opts: &SendOptions,
    ) -> Result<Outcome> {
        let conv_id = Group::conv_id_of(group_id);
        let msg = Message {
            msg_id: opts.msg_id.clone().map(Ok).unwrap_or_else(uuid_v4)?,
            conv_id: conv_id.clone(),
            sender_id: self.device_id.clone(),
            lamport: self.store.next_lamport(&conv_id)?,
            created_at_ms: opts.created_at_ms.unwrap_or_else(now_ms),
            kind: Message::KIND_TEXT,
            text: text.to_string(),
            entities: entities.to_string(),
            expire_after_sec: expire_after_sec as i64,
            ..Message::default()
        };
        self.store.insert_message(&msg)?;
        let mut out = Outcome::new();
        let mut proto = self.chat_to_proto(&msg);
        proto.group_id = group_id.to_string();
        self.fan_out_group(group_id, proto, &mut out)?;
        out.events.push(Event::MessageAdded {
            peer_id: group_id.to_string(),
            message: msg.clone(),
        });
        out.message = Some(msg);
        Ok(out)
    }

    pub fn commit_group_file_message(
        &self,
        group_id: &str,
        file_msg: &ChatMessage,
        opts: &SendOptions,
    ) -> Result<Outcome> {
        let conv_id = Group::conv_id_of(group_id);
        let msg = Message {
            msg_id: file_msg.msg_id.clone(),
            conv_id: conv_id.clone(),
            sender_id: self.device_id.clone(),
            lamport: self.store.next_lamport(&conv_id)?,
            created_at_ms: opts.created_at_ms.unwrap_or_else(now_ms),
            kind: file_msg.kind as i64,
            text: file_msg.text.clone(),
            file_id: Some(file_msg.file_id.clone()),
            file_name: Some(file_msg.file_name.clone()),
            file_size: Some(file_msg.file_size),
            file_sha256: if file_msg.file_sha256.is_empty() {
                None
            } else {
                Some(file_msg.file_sha256.clone())
            },
            file_state: Message::FILE_STATE_PENDING,
            duration_ms: file_msg.duration_ms as i64,
            entities: file_msg.entities.clone(),
            expire_after_sec: file_msg.expire_after_sec as i64,
            album_id: file_msg.album_id.clone(),
            spoiler: file_msg.spoiler,
            ..Message::default()
        };
        self.store.insert_message(&msg)?;
        let mut out = Outcome::new();
        let mut proto = file_msg.clone();
        proto.op_seq = 0;
        self.fan_out_group(group_id, proto, &mut out)?;
        out.events.push(Event::MessageAdded {
            peer_id: group_id.to_string(),
            message: msg.clone(),
        });
        out.message = Some(msg);
        Ok(out)
    }

    fn fan_out_group(
        &self,
        group_id: &str,
        mut proto: ChatMessage,
        out: &mut Outcome,
    ) -> Result<()> {
        proto.sender = self.device_id.clone();
        proto.group_id = group_id.to_string();
        proto.op_seq = 0;
        proto.present |= present_mask(&[2, 12, 13]);
        let recipients = self.store.group_recipients(group_id)?;
        if !recipients.is_empty() {
            let any_online = recipients.iter().any(|m| self.is_online(m));
            self.store.set_send_state(
                &proto.msg_id,
                if any_online {
                    Message::SEND_SENDING
                } else {
                    Message::SEND_QUEUED
                },
            )?;
        }
        for member in &recipients {
            let seq = self
                .store
                .append_op(member, Op::TYPE_MSG, &proto.encode())?;
            // 全员追踪各自序号空间;任一成员游标覆盖即送达。
            self.track_pending(member, seq, &proto.msg_id);
            let mut wire = proto.clone();
            wire.op_seq = seq;
            self.push(out, member, Payload::Chat(wire))?;
        }
        for self_peer in self.store.self_peers()? {
            if recipients.contains(&self_peer.device_id) {
                continue;
            }
            let seq = self
                .store
                .append_op(&self_peer.device_id, Op::TYPE_MSG, &proto.encode())?;
            let mut wire = proto.clone();
            wire.op_seq = seq;
            self.push(out, &self_peer.device_id, Payload::Chat(wire))?;
        }
        Ok(())
    }

    pub fn delete_group_messages(
        &self,
        group_id: &str,
        msg_ids: &[String],
        clear_all: bool,
    ) -> Result<Outcome> {
        let mut out = Outcome::new();
        let conv_id = Group::conv_id_of(group_id);
        if clear_all {
            self.store.clear_conversation(&conv_id, false)?;
        } else {
            self.store.delete_messages(&conv_id, msg_ids)?;
        }
        let payload = ChatDeleted {
            op_seq: 0,
            msg_ids: msg_ids.to_vec(),
            clear_all,
            conv_peer: String::new(),
            group_id: group_id.to_string(),
            present: present_mask(&[2, 3, 5]),
            unknown: Vec::new(),
        };
        let mut targets = self.store.group_recipients(group_id)?;
        for s in self.store.self_peers()? {
            targets.push(s.device_id);
        }
        for target in targets {
            let seq = self
                .store
                .append_op(&target, Op::TYPE_DELETE, &payload.encode())?;
            let mut wire = payload.clone();
            wire.op_seq = seq;
            self.push(&mut out, &target, Payload::ChatDeleted(wire))?;
        }
        out.events.push(Event::MessagesDeleted {
            peer_id: group_id.to_string(),
            msg_ids: msg_ids.to_vec(),
            clear_all,
        });
        Ok(out)
    }

    // ------------------------------------------------------ 回执 / 回应

    /// 标记会话已读(conv_key:群 ID 或对方设备 ID),回执走 ops 补发。
    pub fn mark_read(&self, conv_key: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        let is_group = self.store.get_group(conv_key)?.is_some();
        let conv_id = if is_group {
            Group::conv_id_of(conv_key)
        } else {
            Store::conv_id_for(&self.device_id, conv_key)
        };
        let unread = self.store.unread_incoming(&conv_id, &self.device_id)?;
        if unread.is_empty() {
            return Ok(out);
        }
        let receipt = ReadReceipt {
            reader: self.device_id.clone(),
            conv_peer: if is_group {
                String::new()
            } else {
                conv_key.to_string()
            },
            group_id: if is_group {
                conv_key.to_string()
            } else {
                String::new()
            },
            msg_ids: unread.clone(),
            op_seq: 0,
            present: present_mask(&[1, 2, 3, 4]),
            unknown: Vec::new(),
        };
        self.store.mark_read_by_ids(&unread)?;
        let targets = if is_group {
            self.store.group_recipients(conv_key)?
        } else {
            vec![conv_key.to_string()]
        };
        for t in targets {
            if t == self.device_id {
                continue;
            }
            let seq = self
                .store
                .append_op(&t, Op::TYPE_RECEIPT, &receipt.encode())?;
            let mut wire = receipt.clone();
            wire.op_seq = seq;
            self.push(&mut out, &t, Payload::ReadReceipt(wire))?;
        }
        out.events.push(Event::ReceiptsUpdated {
            conv_key: conv_key.to_string(),
            msg_ids: unread,
        });
        Ok(out)
    }

    /// 设置/取消表情回应(emoji 空串 = 取消)。
    pub fn set_reaction(&self, conv_key: &str, msg_id: &str, emoji: &str) -> Result<Outcome> {
        let mut out = Outcome::new();
        let is_group = self.store.get_group(conv_key)?.is_some();
        let update = ReactionUpdate {
            msg_id: msg_id.to_string(),
            group_id: if is_group {
                conv_key.to_string()
            } else {
                String::new()
            },
            conv_peer: if is_group {
                String::new()
            } else {
                conv_key.to_string()
            },
            device_id: self.device_id.clone(),
            emoji: emoji.to_string(),
            op_seq: 0,
            present: present_mask(&[1, 2, 3, 4, 5]),
            unknown: Vec::new(),
        };
        self.apply_reaction(&self.device_id.clone(), &update, true, &mut out)?;
        let mut targets: Vec<String> = if is_group {
            self.store.group_recipients(conv_key)?
        } else {
            vec![conv_key.to_string()]
        };
        for s in self.store.self_peers()? {
            if !targets.contains(&s.device_id) {
                targets.push(s.device_id);
            }
        }
        for t in targets {
            if t == self.device_id {
                continue;
            }
            let seq = self
                .store
                .append_op(&t, Op::TYPE_REACTION, &update.encode())?;
            let mut wire = update.clone();
            wire.op_seq = seq;
            self.push(&mut out, &t, Payload::Reaction(wire))?;
        }
        Ok(out)
    }

    /// 头像/名称变更后广播资料给全部已配对设备(含离线补发)。
    pub fn broadcast_profile(&self) -> Result<Outcome> {
        let mut out = Outcome::new();
        let Some(profile) = self.lock().profile.clone() else {
            return Ok(out);
        };
        let bytes = profile.encode();
        for p in self.store.all_peers()? {
            let seq = self
                .store
                .append_op(&p.device_id, Op::TYPE_PROFILE, &bytes)?;
            let mut wire = profile.clone();
            wire.op_seq = seq;
            self.push(&mut out, &p.device_id, Payload::ProfileUpdate(wire))?;
        }
        Ok(out)
    }

    // ------------------------------------------------------------ 入向

    /// 处理来自对端的信封字节(活链路与离线邮箱共用同一应用路径)。
    /// peer 必须已配对(传输层鉴权前置);未知 peer 报错,邮箱调用方
    /// 可据此丢弃且不 ack。应用抛错时调用方同样不应 ack 邮箱副本,
    /// 靠重投兜底(应用幂等)。
    pub fn handle_incoming_bytes(&self, peer_id: &str, bytes: &[u8]) -> Result<Outcome> {
        let env = Envelope::decode(bytes)?;
        self.handle_incoming(peer_id, &env)
    }

    pub fn handle_incoming(&self, peer_id: &str, env: &Envelope) -> Result<Outcome> {
        if self.store.get_peer(peer_id)?.is_none() {
            return Err(Error::Store(format!(
                "handleIncoming: unknown peer {peer_id}"
            )));
        }
        let mut out = Outcome::new();
        match &env.payload {
            Some(Payload::Hello(hello)) => self.handle_hello(peer_id, hello, &mut out)?,
            Some(Payload::Chat(chat)) => self.apply_chat(peer_id, chat, &mut out)?,
            Some(Payload::ChatDeleted(del)) => self.apply_delete(peer_id, del, &mut out)?,
            Some(Payload::Clipboard(clip)) => out.events.push(Event::ClipboardReceived {
                peer_id: peer_id.to_string(),
                text: clip.text.clone(),
            }),
            Some(Payload::FileCancel(fc)) => out.events.push(Event::FileCancelled {
                peer_id: peer_id.to_string(),
                file_id: fc.file_id.clone(),
            }),
            Some(Payload::SyncAck(ack)) => {
                self.apply_peer_cursor(peer_id, ack.applied_peer_seq, &mut out)?;
            }
            Some(Payload::FileFetch(ff)) => out.events.push(Event::FileFetchRequested {
                peer_id: peer_id.to_string(),
                file_id: ff.file_id.clone(),
                offset: ff.offset,
                attempt: ff.attempt,
            }),
            Some(Payload::FileData(fd)) => out.events.push(Event::FileDataReceived {
                peer_id: peer_id.to_string(),
                data: fd.clone(),
            }),
            Some(Payload::FileDataAck(fa)) => out.events.push(Event::FileDataAcked {
                peer_id: peer_id.to_string(),
                file_id: fa.file_id.clone(),
                acked_offset: fa.acked_offset,
            }),
            Some(Payload::CallOffer(offer)) => out.events.push(Event::CallOfferReceived {
                peer_id: peer_id.to_string(),
                offer: offer.clone(),
            }),
            Some(Payload::CallAnswer(answer)) => out.events.push(Event::CallAnswerReceived {
                peer_id: peer_id.to_string(),
                answer: answer.clone(),
            }),
            Some(Payload::CallCandidate(cand)) => out.events.push(Event::CallCandidateReceived {
                peer_id: peer_id.to_string(),
                candidate: cand.clone(),
            }),
            Some(Payload::CallEnd(end)) => out.events.push(Event::CallEndReceived {
                peer_id: peer_id.to_string(),
                end: end.clone(),
            }),
            Some(Payload::GroupSync(gs)) => self.apply_group_sync(peer_id, gs, &mut out)?,
            Some(Payload::ReadReceipt(rr)) => self.apply_read_receipt(peer_id, rr, &mut out)?,
            Some(Payload::Reaction(ru)) => self.apply_reaction(peer_id, ru, false, &mut out)?,
            Some(Payload::ProfileUpdate(profile)) => {
                // 与 Dart 一致:空资料(无名无头像)不推进游标、不通知。
                if !profile.device_name.is_empty() || !profile.avatar_png.is_empty() {
                    self.advance_cursor(peer_id, profile.op_seq, &mut out)?;
                    out.events.push(Event::ProfileReceived {
                        peer_id: peer_id.to_string(),
                        profile: profile.clone(),
                    });
                }
            }
            Some(Payload::Noop(noop)) => {
                self.advance_cursor(peer_id, noop.op_seq, &mut out)?;
            }
            Some(Payload::UnpairNotice(notice)) => {
                if notice.device_id == peer_id {
                    out.events.push(Event::UnpairNoticeReceived {
                        peer_id: peer_id.to_string(),
                    });
                }
            }
            Some(Payload::DirectSignal(signal)) => {
                out.events.push(Event::DirectSignalReceived {
                    peer_id: peer_id.to_string(),
                    data: signal.data.clone(),
                });
            }
            Some(Payload::Heartbeat(hb)) => {
                if !hb.reply {
                    self.push(
                        &mut out,
                        peer_id,
                        Payload::Heartbeat(Heartbeat {
                            at_ms: hb.at_ms,
                            reply: true,
                            present: present_mask(&[1, 2]),
                            unknown: Vec::new(),
                        }),
                    )?;
                }
            }
            // LinkAuth 鉴权在 attach 前由传输层完成;FileOffer/Answer
            // 走传输服务;无 payload/未知 oneof 忽略。
            Some(Payload::LinkAuth(_))
            | Some(Payload::FileOffer(_))
            | Some(Payload::FileAnswer(_))
            | None => {}
        }
        Ok(out)
    }

    fn is_group_member(&self, group_id: &str, device_id: &str) -> Result<bool> {
        Ok(self
            .store
            .get_group(group_id)?
            .map(|g| g.member_ids.iter().any(|m| m == device_id))
            .unwrap_or(false))
    }

    fn apply_chat(&self, peer_id: &str, chat: &ChatMessage, out: &mut Outcome) -> Result<()> {
        // 入向授权(失败丢弃业务但推进游标+ACK,防毒丸卡死)。
        let from_self = self.store.is_self_device(peer_id)?;
        let conv_peer_forged =
            !chat.conv_peer.is_empty() && chat.conv_peer != peer_id && !from_self;
        let sender_forged = !chat.sender.is_empty()
            && chat.sender != peer_id
            && !from_self
            && !(!chat.group_id.is_empty()
                && self.is_group_member(&chat.group_id, &chat.sender)?
                && self.is_group_member(&chat.group_id, peer_id)?);
        if conv_peer_forged || sender_forged {
            self.advance_cursor(peer_id, chat.op_seq, out)?;
            return Ok(());
        }
        let sender_id = if chat.sender.is_empty() {
            peer_id.to_string()
        } else {
            chat.sender.clone()
        };
        let (conv_id, conv_key) = if !chat.group_id.is_empty() {
            let conv_id = Group::conv_id_of(&chat.group_id);
            self.store.ensure_conversation(&conv_id, &chat.group_id)?;
            (conv_id, chat.group_id.clone())
        } else {
            let conv_peer = if chat.conv_peer.is_empty() {
                peer_id.to_string()
            } else {
                chat.conv_peer.clone()
            };
            let conv_id = Store::conv_id_for(&self.device_id, &conv_peer);
            self.store.ensure_conversation(&conv_id, &conv_peer)?;
            (conv_id, conv_peer)
        };
        let msg = Message {
            msg_id: chat.msg_id.clone(),
            conv_id,
            sender_id: sender_id.clone(),
            lamport: chat.lamport,
            created_at_ms: chat.created_at_ms,
            kind: chat.kind as i64,
            text: chat.text.clone(),
            file_id: opt_str(&chat.file_id),
            file_name: opt_str(&chat.file_name),
            file_size: if chat.file_size == 0 {
                None
            } else {
                Some(chat.file_size)
            },
            file_sha256: opt_str(&chat.file_sha256),
            file_state: if Message::has_file_payload(chat.kind as i64) {
                Message::FILE_STATE_PENDING
            } else {
                0
            },
            duration_ms: chat.duration_ms as i64,
            entities: chat.entities.clone(),
            expire_after_sec: chat.expire_after_sec as i64,
            album_id: chat.album_id.clone(),
            spoiler: chat.spoiler,
            edited: chat.edited,
            ..Message::default()
        };
        self.store.observe_lamport(&msg.conv_id, msg.lamport)?;
        // 编辑更新:同 msg_id 已存在且 edited → 覆盖正文,不新增。
        if chat.edited && self.store.get_message(&chat.msg_id)?.is_some() {
            self.store
                .update_message_text(&chat.msg_id, &chat.text, &chat.entities)?;
            self.advance_cursor(peer_id, chat.op_seq, out)?;
            out.events.push(Event::MessageStateChanged {
                msg_id: chat.msg_id.clone(),
            });
            return Ok(());
        }
        let is_new = self.store.insert_message(&msg)?;
        self.advance_cursor(peer_id, chat.op_seq, out)?;
        if is_new {
            out.events.push(Event::MessageAdded {
                peer_id: conv_key,
                message: msg.clone(),
            });
            if Message::has_file_payload(msg.kind) {
                out.events.push(Event::FileMessageArrived {
                    peer_id: if sender_id == self.device_id {
                        peer_id.to_string()
                    } else {
                        sender_id.clone()
                    },
                    message: msg,
                });
            }
            // 入向镜像给我的设备(镜像来源不再二次转发,防回环)。
            // 注意与 Dart 一致:镜像只带基础字段,不带 entities/expire/
            // album/spoiler/edited(旧行为,线兼容面的一部分)。
            if (!chat.group_id.is_empty() || chat.conv_peer.is_empty())
                && !from_self
                && !self.store.self_peers()?.is_empty()
            {
                let mirror = ChatMessage {
                    msg_id: chat.msg_id.clone(),
                    op_seq: 0,
                    lamport: chat.lamport,
                    created_at_ms: chat.created_at_ms,
                    kind: chat.kind,
                    text: chat.text.clone(),
                    file_id: chat.file_id.clone(),
                    file_name: chat.file_name.clone(),
                    file_size: chat.file_size,
                    file_sha256: chat.file_sha256.clone(),
                    conv_peer: if chat.group_id.is_empty() {
                        peer_id.to_string()
                    } else {
                        String::new()
                    },
                    sender: sender_id,
                    group_id: chat.group_id.clone(),
                    duration_ms: chat.duration_ms,
                    read: false,
                    entities: String::new(),
                    expire_after_sec: 0,
                    album_id: String::new(),
                    spoiler: false,
                    edited: false,
                    present: present_mask(&[1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]),
                    unknown: Vec::new(),
                };
                for self_peer in self.store.self_peers()? {
                    if self_peer.device_id == peer_id {
                        continue;
                    }
                    let seq = self.store.append_op(
                        &self_peer.device_id,
                        Op::TYPE_MSG,
                        &mirror.encode(),
                    )?;
                    let mut wire = mirror.clone();
                    wire.op_seq = seq;
                    self.push(out, &self_peer.device_id, Payload::Chat(wire))?;
                }
            }
        }
        Ok(())
    }

    fn apply_delete(&self, peer_id: &str, del: &ChatDeleted, out: &mut Outcome) -> Result<()> {
        let from_self = self.store.is_self_device(peer_id)?;
        let group_forged = !del.group_id.is_empty()
            && !from_self
            && !self.is_group_member(&del.group_id, peer_id)?;
        let conv_peer_forged = !del.conv_peer.is_empty() && del.conv_peer != peer_id && !from_self;
        if group_forged || conv_peer_forged {
            self.advance_cursor(peer_id, del.op_seq, out)?;
            return Ok(());
        }
        let conv_key = if !del.group_id.is_empty() {
            let conv_id = Group::conv_id_of(&del.group_id);
            if del.clear_all {
                self.store.clear_conversation(&conv_id, false)?;
            } else {
                self.store.delete_messages(&conv_id, &del.msg_ids)?;
            }
            del.group_id.clone()
        } else {
            let conv_peer = if del.conv_peer.is_empty() {
                peer_id.to_string()
            } else {
                del.conv_peer.clone()
            };
            let conv_id = Store::conv_id_for(&self.device_id, &conv_peer);
            if del.clear_all {
                self.store.clear_conversation(&conv_id, false)?;
            } else {
                self.store.delete_messages(&conv_id, &del.msg_ids)?;
            }
            conv_peer
        };
        self.advance_cursor(peer_id, del.op_seq, out)?;
        out.events.push(Event::MessagesDeleted {
            peer_id: conv_key,
            msg_ids: del.msg_ids.clone(),
            clear_all: del.clear_all,
        });
        // 入向删除镜像(仅原始 1:1 删除)。
        if del.conv_peer.is_empty()
            && del.group_id.is_empty()
            && !from_self
            && !self.store.self_peers()?.is_empty()
        {
            let payload = ChatDeleted {
                op_seq: 0,
                msg_ids: del.msg_ids.clone(),
                clear_all: del.clear_all,
                conv_peer: peer_id.to_string(),
                group_id: String::new(),
                present: present_mask(&[2, 3, 4]),
                unknown: Vec::new(),
            };
            for self_peer in self.store.self_peers()? {
                if self_peer.device_id == peer_id {
                    continue;
                }
                let seq = self.store.append_op(
                    &self_peer.device_id,
                    Op::TYPE_DELETE,
                    &payload.encode(),
                )?;
                let mut wire = payload.clone();
                wire.op_seq = seq;
                self.push(out, &self_peer.device_id, Payload::ChatDeleted(wire))?;
            }
        }
        Ok(())
    }

    fn apply_group_sync(&self, peer_id: &str, gs: &GroupSync, out: &mut Outcome) -> Result<()> {
        self.advance_cursor(peer_id, gs.op_seq, out)?;
        if gs.group_id.is_empty() {
            return Ok(());
        }
        // 入向授权:群定义只能由成员(或自设备镜像)变更。
        let existing = self.store.get_group(&gs.group_id)?;
        let from_self = self.store.is_self_device(peer_id)?;
        let allowed = from_self
            || match &existing {
                Some(g) => g.member_ids.iter().any(|m| m == peer_id),
                None => gs.member_ids.iter().any(|m| m == peer_id),
            };
        if !allowed {
            return Ok(());
        }
        if gs.dissolved {
            if existing.is_some() {
                self.store.delete_group(&gs.group_id, false)?;
                out.events.push(Event::GroupSynced {
                    group_id: gs.group_id.clone(),
                });
            }
            return Ok(());
        }
        if gs.member_ids.is_empty() {
            return Ok(());
        }
        if !gs.member_ids.iter().any(|m| m == &self.device_id) {
            // 多设备群镜像:来源自设备仍是成员且本机未建群 → 接受定义。
            if existing.is_none() && from_self && gs.member_ids.iter().any(|m| m == peer_id) {
                self.store.insert_group(&Group {
                    id: gs.group_id.clone(),
                    name: gs.name.clone(),
                    created_at_ms: gs.created_at_ms,
                    member_ids: gs.member_ids.clone(),
                })?;
                if !gs.avatar_png.is_empty() {
                    out.events.push(Event::GroupAvatarReceived {
                        group_id: gs.group_id.clone(),
                        avatar_png: gs.avatar_png.clone(),
                    });
                }
                out.events.push(Event::GroupSynced {
                    group_id: gs.group_id.clone(),
                });
                return Ok(());
            }
            // 被移出群 / 自设备退群镜像(保留历史)。
            if existing.is_some() {
                self.store.delete_group(&gs.group_id, from_self)?;
                out.events.push(Event::GroupSynced {
                    group_id: gs.group_id.clone(),
                });
            }
            return Ok(());
        }
        self.store.insert_group(&Group {
            id: gs.group_id.clone(),
            name: gs.name.clone(),
            created_at_ms: gs.created_at_ms,
            member_ids: gs.member_ids.clone(),
        })?;
        if !gs.avatar_png.is_empty() {
            out.events.push(Event::GroupAvatarReceived {
                group_id: gs.group_id.clone(),
                avatar_png: gs.avatar_png.clone(),
            });
        }
        out.events.push(Event::GroupSynced {
            group_id: gs.group_id.clone(),
        });
        Ok(())
    }

    fn apply_read_receipt(&self, peer_id: &str, rr: &ReadReceipt, out: &mut Outcome) -> Result<()> {
        self.advance_cursor(peer_id, rr.op_seq, out)?;
        if rr.msg_ids.is_empty() {
            return Ok(());
        }
        if rr.reader != peer_id && !self.store.is_self_device(peer_id)? {
            return Ok(());
        }
        let mut authors = vec![self.device_id.clone()];
        for s in self.store.self_peers()? {
            authors.push(s.device_id);
        }
        let changed = self.store.mark_read(&rr.msg_ids, &authors)?;
        let conv_key = if !rr.group_id.is_empty() {
            rr.group_id.clone()
        } else if !rr.conv_peer.is_empty() {
            rr.conv_peer.clone()
        } else {
            peer_id.to_string()
        };
        if changed > 0 {
            out.events.push(Event::ReceiptsUpdated {
                conv_key,
                msg_ids: rr.msg_ids.clone(),
            });
        }
        // 转发给我的其他设备(自设备来源不再转发,防乒乓;重分配 seq)。
        // 落库 payload 保留来源 op_seq(与 Dart 一致,重放时回填覆盖)。
        if !self.store.is_self_device(peer_id)? {
            for self_peer in self.store.self_peers()? {
                if self_peer.device_id == peer_id {
                    continue;
                }
                let seq =
                    self.store
                        .append_op(&self_peer.device_id, Op::TYPE_RECEIPT, &rr.encode())?;
                let mut wire = rr.clone();
                wire.op_seq = seq;
                self.push(out, &self_peer.device_id, Payload::ReadReceipt(wire))?;
            }
        }
        Ok(())
    }

    fn apply_reaction(
        &self,
        peer_id: &str,
        ru: &ReactionUpdate,
        local: bool,
        out: &mut Outcome,
    ) -> Result<()> {
        self.advance_cursor(peer_id, ru.op_seq, out)?;
        if ru.msg_id.is_empty() || ru.device_id.is_empty() {
            return Ok(());
        }
        if !local && ru.device_id != peer_id && !self.store.is_self_device(peer_id)? {
            return Ok(());
        }
        self.store
            .update_reaction(&ru.msg_id, &ru.device_id, &ru.emoji)?;
        let conv_key = if !ru.group_id.is_empty() {
            ru.group_id.clone()
        } else if !ru.conv_peer.is_empty() {
            ru.conv_peer.clone()
        } else {
            peer_id.to_string()
        };
        out.events.push(Event::ReactionsChanged {
            conv_key,
            msg_id: ru.msg_id.clone(),
        });
        if !local && !self.store.is_self_device(peer_id)? {
            for self_peer in self.store.self_peers()? {
                if self_peer.device_id == peer_id {
                    continue;
                }
                let seq =
                    self.store
                        .append_op(&self_peer.device_id, Op::TYPE_REACTION, &ru.encode())?;
                let mut wire = ru.clone();
                wire.op_seq = seq;
                self.push(out, &self_peer.device_id, Payload::Reaction(wire))?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------ Hello / 游标

    fn handle_hello(&self, peer_id: &str, hello: &Hello, out: &mut Outcome) -> Result<()> {
        let mut cursor = hello.applied_peer_seq;
        let epoch = hello.epoch;
        // epoch<=0:旧版本/非法,无纪元概念,不重置。
        if epoch > 0 {
            let stored = self
                .store
                .get_peer(peer_id)?
                .map(|p| p.peer_epoch)
                .unwrap_or(0);
            if stored == 0 {
                // 首次见到:只记录不重置(既有游标是真实进度)。
                self.store.set_peer_epoch(peer_id, epoch)?;
            } else if stored != epoch {
                // 对端重装/清库:序号空间重置,双向游标清零全量重放,
                // 并回发 Hello 请对端从 0 重放它的新 ops。
                self.store.set_my_applied_seq(peer_id, 0)?;
                self.store.set_peer_applied_seq(peer_id, 0)?;
                self.lock().applied_ops.remove(peer_id);
                self.store.set_peer_epoch(peer_id, epoch)?;
                cursor = 0;
                let hello = self.build_hello(peer_id)?;
                out.outgoing.push(Outgoing {
                    peer_id: peer_id.to_string(),
                    envelope: hello,
                    mailbox_safe: false,
                });
            }
        }
        let clamped = self.apply_peer_cursor(peer_id, cursor, out)?;
        self.replay_ops(peer_id, clamped, out)
    }

    /// 应用对端回报游标,返回钳制值。越界(负/超已发最大)整体不采信:
    /// 不记录、不压缩、不标送达;重放仍按钳制值(负数→0 全量,幂等)。
    fn apply_peer_cursor(&self, peer_id: &str, cursor: i64, out: &mut Outcome) -> Result<i64> {
        let clamped = self.store.clamp_peer_cursor(peer_id, cursor)?;
        if cursor >= 0 && cursor == clamped {
            self.store.set_peer_applied_seq(peer_id, cursor)?;
            self.store.compact_ops(peer_id, cursor)?;
            self.mark_delivered(peer_id, cursor, out)?;
        }
        Ok(clamped)
    }

    /// 重放本端 ops(对端重连补发),按分配 seq 回填 op_seq。
    /// 过期墓碑已由 store.ops_since 转 noop 占位。
    fn replay_ops(&self, peer_id: &str, since_seq: i64, out: &mut Outcome) -> Result<()> {
        for op in self.store.ops_since(peer_id, since_seq)? {
            let payload = match op.op_type.as_str() {
                Op::TYPE_MSG => {
                    let mut chat = ChatMessage::decode(&op.payload)?;
                    chat.op_seq = op.seq;
                    Payload::Chat(chat)
                }
                Op::TYPE_GROUP => {
                    let mut gs = GroupSync::decode(&op.payload)?;
                    gs.op_seq = op.seq;
                    Payload::GroupSync(gs)
                }
                Op::TYPE_PROFILE => {
                    let mut pu = ProfileUpdate::decode(&op.payload)?;
                    pu.op_seq = op.seq;
                    Payload::ProfileUpdate(pu)
                }
                Op::TYPE_REACTION => {
                    let mut ru = ReactionUpdate::decode(&op.payload)?;
                    ru.op_seq = op.seq;
                    Payload::Reaction(ru)
                }
                Op::TYPE_RECEIPT => {
                    let mut rr = ReadReceipt::decode(&op.payload)?;
                    rr.op_seq = op.seq;
                    Payload::ReadReceipt(rr)
                }
                Op::TYPE_NOOP => Payload::Noop(Noop {
                    op_seq: op.seq,
                    present: present_mask(&[1]),
                    unknown: Vec::new(),
                }),
                // delete/clear 及未知类型:与 Dart else 分支一致按删除重建
                // (只保留已知字段,未知字段不带出)。
                _ => {
                    let del = ChatDeleted::decode(&op.payload)?;
                    Payload::ChatDeleted(ChatDeleted {
                        op_seq: op.seq,
                        msg_ids: del.msg_ids,
                        clear_all: del.clear_all,
                        conv_peer: del.conv_peer,
                        group_id: del.group_id,
                        present: present_mask(&[1, 2, 3, 4, 5]),
                        unknown: Vec::new(),
                    })
                }
            };
            self.push(out, peer_id, payload)?;
        }
        Ok(())
    }

    /// 推进"我已应用对方 op"游标并回 ACK。只按连续前缀推进:
    /// 空洞时游标停在洞前并主动发 Hello 请对端补洞。
    fn advance_cursor(&self, peer_id: &str, op_seq: i64, out: &mut Outcome) -> Result<()> {
        if op_seq == 0 {
            return Ok(());
        }
        let Some(peer) = self.store.get_peer(peer_id)? else {
            return Ok(());
        };
        if op_seq <= peer.my_applied_seq {
            return Ok(());
        }
        let prefix = {
            let mut st = self.lock();
            let set = st.applied_ops.entry(peer_id.to_string()).or_default();
            set.insert(op_seq);
            let mut prefix = peer.my_applied_seq;
            while set.contains(&(prefix + 1)) {
                prefix += 1;
            }
            if prefix > peer.my_applied_seq {
                set.retain(|applied| *applied > prefix);
            }
            prefix
        };
        if prefix > peer.my_applied_seq {
            self.store.set_my_applied_seq(peer_id, prefix)?;
            self.push(
                out,
                peer_id,
                Payload::SyncAck(SyncAck {
                    envelope_ids: Vec::new(),
                    applied_peer_seq: prefix,
                    present: present_mask(&[2]),
                    unknown: Vec::new(),
                }),
            )?;
        } else if op_seq > prefix + 1 {
            self.push(
                out,
                peer_id,
                Payload::Hello(Hello {
                    applied_peer_seq: prefix,
                    epoch: self.store.local_epoch()?,
                    present: present_mask(&[1, 2]),
                    unknown: Vec::new(),
                }),
            )?;
        }
        Ok(())
    }

    /// 解绑后清理该 peer 内存游标状态,防重新配对时旧序号污染。
    pub fn reset_peer_sync_state(&self, peer_id: &str) {
        let mut st = self.lock();
        st.applied_ops.remove(peer_id);
        st.pending_acks.remove(peer_id);
        st.online.remove(peer_id);
    }
}

/// present 位掩码(bit=字段号):与 Dart 构造点显式赋值字段对齐。
const fn present_mask(fields: &[u64]) -> u64 {
    let mut m = 0u64;
    let mut i = 0;
    while i < fields.len() {
        m |= 1u64 << fields[i];
        i += 1;
    }
    m
}

fn opt_str(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}
