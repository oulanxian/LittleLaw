//! 阶段 4 sync 引擎测试:双引擎互通、游标/纪元/墓碑/去重/授权/镜像。
//! 金标字节对齐见 tests/sync_golden.rs(Dart 生成向量)。

use std::sync::Arc;

use llcore::proto::{ChatMessage, Envelope, Hello, Payload};
use llcore::store::{Group, Message, Peer, Store};
use llcore::sync::{Event, Outcome, SendOptions, SyncEngine};

fn peer(id: &str, is_self: bool) -> Peer {
    Peer {
        device_id: id.into(),
        device_name: id.into(),
        platform: "test".into(),
        cert_fingerprint: "ff".repeat(32),
        token: "tok".into(),
        is_self_device: is_self,
        paired_at_ms: 1,
        ..Peer::default()
    }
}

struct Node {
    engine: SyncEngine,
    store: Arc<Store>,
}

fn node(me: &str, peers: &[(&str, bool)]) -> Node {
    let store = Arc::new(Store::open_in_memory().unwrap());
    for (id, is_self) in peers {
        store.upsert_peer(&peer(id, *is_self)).unwrap();
    }
    let engine = SyncEngine::new(Arc::clone(&store), me);
    Node { engine, store }
}

/// 把 outcome 的 outgoing 按目标投递给对端引擎,返回对端 outcome 合集。
fn deliver(from: &Outcome, to: &Node, from_id: &str) -> Outcome {
    let mut all = Outcome::default();
    for o in &from.outgoing {
        let got = to.engine.handle_incoming(from_id, &o.envelope).unwrap();
        all.outgoing.extend(got.outgoing);
        all.events.extend(got.events);
    }
    all
}

fn opts(id: &str, at: i64) -> SendOptions {
    SendOptions {
        msg_id: Some(id.into()),
        created_at_ms: Some(at),
    }
}

#[test]
fn two_engines_exchange_text_and_ack_compacts() {
    let a = node("dev-a", &[("dev-b", false)]);
    let b = node("dev-b", &[("dev-a", false)]);
    a.engine.link_up("dev-b").unwrap();
    b.engine.link_up("dev-a").unwrap();

    let sent = a
        .engine
        .send_text("dev-b", "hello", "", 0, &opts("m1", 1000))
        .unwrap();
    assert_eq!(
        sent.message.as_ref().unwrap().send_state,
        Message::SEND_SENDING
    );
    let at_b = deliver(&sent, &b, "dev-a");
    let msg = b.store.get_message("m1").unwrap().unwrap();
    assert_eq!(msg.text, "hello");
    assert_eq!(msg.sender_id, "dev-a");
    assert_eq!(
        b.store.get_peer("dev-a").unwrap().unwrap().my_applied_seq,
        1
    );
    // B 回 ACK → A 标送达 + ops 压缩。
    let ack_back = deliver(&at_b, &a, "dev-b");
    assert!(ack_back.events.iter().any(|e| matches!(
        e,
        Event::MessageStateChanged { msg_id } if msg_id == "m1"
    )));
    assert_eq!(
        a.store.get_message("m1").unwrap().unwrap().send_state,
        Message::SEND_OK
    );
    assert!(a.store.ops_since("dev-b", 0).unwrap().is_empty());

    // 重复投递同一信封:去重,不重复事件、游标不回退。
    let dup = deliver(&sent, &b, "dev-a");
    assert!(!dup
        .events
        .iter()
        .any(|e| matches!(e, Event::MessageAdded { .. })));
    assert_eq!(
        b.store.get_peer("dev-a").unwrap().unwrap().my_applied_seq,
        1
    );
}

#[test]
fn offline_queue_then_hello_replay() {
    let a = node("dev-a", &[("dev-b", false)]);
    let b = node("dev-b", &[("dev-a", false)]);
    // 离线发送:queued,ops 留表。
    let sent = a
        .engine
        .send_text("dev-b", "offline", "", 0, &opts("m-off", 2000))
        .unwrap();
    assert_eq!(sent.message.unwrap().send_state, Message::SEND_QUEUED);
    // B 上线发 Hello(cursor=0)→ A 重放 ops。
    let hello = b.engine.build_hello("dev-a").unwrap();
    let replay = a.engine.handle_incoming("dev-b", &hello).unwrap();
    assert_eq!(replay.outgoing.len(), 1);
    deliver(&replay, &b, "dev-a");
    assert_eq!(
        b.store.get_message("m-off").unwrap().unwrap().text,
        "offline"
    );
}

#[test]
fn cursor_gap_holds_prefix_and_requests_replay() {
    let b = node("dev-b", &[("dev-a", false)]);
    let chat = |seq: i64, id: &str| Envelope {
        id: format!("env-{id}"),
        payload: Some(Payload::Chat(ChatMessage {
            msg_id: id.into(),
            op_seq: seq,
            lamport: seq,
            created_at_ms: seq,
            text: id.into(),
            ..ChatMessage::default()
        })),
        present: 0,
        unknown: Vec::new(),
    };
    // 先到 seq=3:游标停在 0,回 Hello 请补洞,不回 ACK。
    let out = b.engine.handle_incoming("dev-a", &chat(3, "g3")).unwrap();
    assert_eq!(
        b.store.get_peer("dev-a").unwrap().unwrap().my_applied_seq,
        0
    );
    assert!(matches!(
        out.outgoing[0].envelope.payload,
        Some(Payload::Hello(Hello {
            applied_peer_seq: 0,
            ..
        }))
    ));
    // 补 1、2:前缀连续推进到 3 并 ACK(3)。
    b.engine.handle_incoming("dev-a", &chat(1, "g1")).unwrap();
    let out = b.engine.handle_incoming("dev-a", &chat(2, "g2")).unwrap();
    assert_eq!(
        b.store.get_peer("dev-a").unwrap().unwrap().my_applied_seq,
        3
    );
    assert!(out.outgoing.iter().any(|o| matches!(
        o.envelope.payload,
        Some(Payload::SyncAck(ref ack)) if ack.applied_peer_seq == 3
    )));
}

#[test]
fn epoch_first_seen_records_change_resets() {
    let a = node("dev-a", &[("dev-b", false)]);
    a.engine
        .send_text("dev-b", "before", "", 0, &opts("e1", 1))
        .unwrap();
    a.store.set_my_applied_seq("dev-b", 5).unwrap();
    a.store.set_peer_applied_seq("dev-b", 5).unwrap();
    let hello = |cursor: i64, epoch: i64| Envelope {
        id: "h".into(),
        payload: Some(Payload::Hello(Hello {
            applied_peer_seq: cursor,
            epoch,
            present: 0,
            unknown: Vec::new(),
        })),
        present: 0,
        unknown: Vec::new(),
    };
    // 首次见 epoch=111:只记录,游标不动(cursor=0 重放 1 条)。
    a.engine.handle_incoming("dev-b", &hello(0, 111)).unwrap();
    let p = a.store.get_peer("dev-b").unwrap().unwrap();
    assert_eq!(p.peer_epoch, 111);
    assert_eq!(p.my_applied_seq, 5);
    // epoch 变 222:双向清零、回 Hello、全量重放(cursor=99 不采信)。
    a.store.set_my_applied_seq("dev-b", 5).unwrap();
    a.store.set_peer_applied_seq("dev-b", 5).unwrap();
    let out = a.engine.handle_incoming("dev-b", &hello(99, 222)).unwrap();
    let p = a.store.get_peer("dev-b").unwrap().unwrap();
    assert_eq!(p.peer_epoch, 222);
    assert_eq!(p.my_applied_seq, 0);
    assert_eq!(p.peer_applied_seq, 0);
    assert!(out
        .outgoing
        .iter()
        .any(|o| matches!(o.envelope.payload, Some(Payload::Hello(_)))));
    assert!(out
        .outgoing
        .iter()
        .any(|o| matches!(o.envelope.payload, Some(Payload::Chat(_)))));
    // epoch=0 旧端:不重置。
    a.store.set_my_applied_seq("dev-b", 7).unwrap();
    a.engine.handle_incoming("dev-b", &hello(0, 0)).unwrap();
    assert_eq!(
        a.store.get_peer("dev-b").unwrap().unwrap().my_applied_seq,
        7
    );
}

#[test]
fn forged_cursor_not_trusted() {
    let a = node("dev-a", &[("dev-b", false)]);
    a.engine.link_up("dev-b").unwrap();
    a.engine
        .send_text("dev-b", "pending", "", 0, &opts("f1", 1))
        .unwrap();
    let hello = |cursor: i64| Envelope {
        id: "h".into(),
        payload: Some(Payload::Hello(Hello {
            applied_peer_seq: cursor,
            epoch: 0,
            present: 0,
            unknown: Vec::new(),
        })),
        present: 0,
        unknown: Vec::new(),
    };
    a.engine.handle_incoming("dev-b", &hello(999999)).unwrap();
    assert_eq!(a.store.ops_since("dev-b", 0).unwrap().len(), 1);
    assert_eq!(
        a.store.get_message("f1").unwrap().unwrap().send_state,
        Message::SEND_SENDING
    );
    assert_eq!(
        a.store.get_peer("dev-b").unwrap().unwrap().peer_applied_seq,
        0
    );
    a.engine.handle_incoming("dev-b", &hello(-3)).unwrap();
    assert_eq!(a.store.ops_since("dev-b", 0).unwrap().len(), 1);
    // 合法游标生效。
    a.engine.handle_incoming("dev-b", &hello(1)).unwrap();
    assert!(a.store.ops_since("dev-b", 0).unwrap().is_empty());
    assert_eq!(
        a.store.get_message("f1").unwrap().unwrap().send_state,
        Message::SEND_OK
    );
}

#[test]
fn delete_tombstone_blocks_resurrection() {
    let a = node("dev-a", &[("dev-b", false)]);
    let b = node("dev-b", &[("dev-a", false)]);
    let sent = a
        .engine
        .send_text("dev-b", "gone", "", 0, &opts("d1", 1))
        .unwrap();
    deliver(&sent, &b, "dev-a");
    let del = a
        .engine
        .delete_messages("dev-b", &["d1".to_string()], false)
        .unwrap();
    deliver(&del, &b, "dev-a");
    assert!(b.store.get_message("d1").unwrap().is_none());
    // 迟到的原消息重投:墓碑挡住,不复活。
    deliver(&sent, &b, "dev-a");
    assert!(b.store.get_message("d1").unwrap().is_none());
}

#[test]
fn delete_single_message_peer_and_mirror_keep_rest() {
    // 回归:iOS 删一条,Mac 整个聊天清空。根因是
    // ChatDeleted.clear_all=false 经 proto put_bool
    // 恒写 1,接收端按 clear_all 清会话;此处三条删
    // 一条,对端与自设备镜像都必须只少一条。
    let a = node("dev-a", &[("dev-b", false), ("dev-c", true)]);
    let b = node("dev-b", &[("dev-a", false)]);
    let c = node("dev-c", &[("dev-a", true), ("dev-b", false)]);
    // 投递前过一遍线编码往返:deliver 直传对象会绕过
    // proto encode,put_bool 类线格式 bug 测不出来。
    let only = |out: &Outcome, peer: &str| Outcome {
        outgoing: out
            .outgoing
            .iter()
            .filter(|o| o.peer_id == peer)
            .map(|o| llcore::sync::Outgoing {
                peer_id: o.peer_id.clone(),
                envelope: Envelope::decode(&o.envelope.encode()).unwrap(),
                mailbox_safe: o.mailbox_safe,
            })
            .collect(),
        ..Outcome::default()
    };
    for (id, text) in [("d1", "one"), ("d2", "two"), ("d3", "three")] {
        let sent = a
            .engine
            .send_text("dev-b", text, "", 0, &opts(id, 1))
            .unwrap();
        deliver(&only(&sent, "dev-b"), &b, "dev-a");
        deliver(&only(&sent, "dev-c"), &c, "dev-a");
    }
    for store in [&b.store, &c.store] {
        for id in ["d1", "d2", "d3"] {
            assert!(store.get_message(id).unwrap().is_some(), "{id} 应先到达");
        }
    }
    let del = a
        .engine
        .delete_messages("dev-b", &["d2".to_string()], false)
        .unwrap();
    // 线上载荷本身 clear_all 必须为 false、只带 d2。
    for o in &del.outgoing {
        let wire = Envelope::decode(&o.envelope.encode()).unwrap();
        if let Some(Payload::ChatDeleted(d)) = &wire.payload {
            assert!(!d.clear_all, "delete op 不得带 clear_all");
            assert_eq!(d.msg_ids, vec!["d2".to_string()]);
        }
    }
    let at_b = deliver(&only(&del, "dev-b"), &b, "dev-a");
    let at_c = deliver(&only(&del, "dev-c"), &c, "dev-a");
    for (name, store, outcome) in [("peer", &b.store, &at_b), ("mirror", &c.store, &at_c)] {
        assert!(store.get_message("d2").unwrap().is_none(), "{name}: d2 应删");
        assert!(store.get_message("d1").unwrap().is_some(), "{name}: d1 不得误删");
        assert!(store.get_message("d3").unwrap().is_some(), "{name}: d3 不得误删");
        assert!(
            outcome.events.iter().any(|e| matches!(
                e,
                Event::MessagesDeleted { msg_ids, clear_all, .. }
                    if msg_ids == &vec!["d2".to_string()] && !clear_all
            )),
            "{name}: MessagesDeleted 事件应只含 d2 且 clear_all=false: {:?}",
            outcome.events
        );
    }
    // 本端同样只少一条。
    assert!(a.store.get_message("d1").unwrap().is_some());
    assert!(a.store.get_message("d2").unwrap().is_none());
    assert!(a.store.get_message("d3").unwrap().is_some());
}

#[test]
fn lamport_observe_then_next() {
    let b = node("dev-b", &[("dev-a", false)]);
    let env = Envelope {
        id: "e".into(),
        payload: Some(Payload::Chat(ChatMessage {
            msg_id: "l1".into(),
            op_seq: 1,
            lamport: 41,
            created_at_ms: 1,
            text: "x".into(),
            ..ChatMessage::default()
        })),
        present: 0,
        unknown: Vec::new(),
    };
    b.engine.handle_incoming("dev-a", &env).unwrap();
    let sent = b
        .engine
        .send_text("dev-a", "reply", "", 0, &opts("l2", 2))
        .unwrap();
    assert_eq!(sent.message.unwrap().lamport, 42);
}

#[test]
fn forged_sender_and_conv_peer_dropped_but_cursor_advances() {
    let b = node("dev-b", &[("dev-a", false), ("dev-victim", false)]);
    let forged = Envelope {
        id: "e".into(),
        payload: Some(Payload::Chat(ChatMessage {
            msg_id: "bad1".into(),
            op_seq: 1,
            lamport: 1,
            created_at_ms: 1,
            text: "fake".into(),
            sender: "dev-victim".into(),
            ..ChatMessage::default()
        })),
        present: 0,
        unknown: Vec::new(),
    };
    b.engine.handle_incoming("dev-a", &forged).unwrap();
    assert!(b.store.get_message("bad1").unwrap().is_none());
    assert_eq!(
        b.store.get_peer("dev-a").unwrap().unwrap().my_applied_seq,
        1
    );
}

#[test]
fn self_device_mirror_roundtrip() {
    // A 手机 --好友 B;A 电脑 C 是 A 的自设备。
    let a = node("dev-a", &[("dev-b", false), ("dev-c", true)]);
    let c = node("dev-c", &[("dev-a", true), ("dev-b", false)]);
    let sent = a
        .engine
        .send_text("dev-b", "mirror me", "", 0, &opts("mm1", 1))
        .unwrap();
    assert_eq!(sent.outgoing.len(), 2); // 直发 B + 镜像 C
    let to_c = Outcome {
        outgoing: sent
            .outgoing
            .iter()
            .filter(|o| o.peer_id == "dev-c")
            .cloned()
            .collect(),
        ..Outcome::default()
    };
    deliver(&to_c, &c, "dev-a");
    let m = c.store.get_message("mm1").unwrap().unwrap();
    assert_eq!(m.conv_id, Store::conv_id_for("dev-c", "dev-b"));
    assert_eq!(m.sender_id, "dev-a");
}

#[test]
fn group_fanout_receipt_reaction() {
    let a = node("dev-a", &[("dev-b", false)]);
    let b = node("dev-b", &[("dev-a", false)]);
    let group = Group {
        id: "g1".into(),
        name: "群".into(),
        created_at_ms: 1,
        member_ids: vec!["dev-a".into(), "dev-b".into()],
    };
    a.store.insert_group(&group).unwrap();
    let sync = a
        .engine
        .broadcast_group_sync(&group, &[], false, &[])
        .unwrap();
    deliver(&sync, &b, "dev-a");
    assert!(b.store.get_group("g1").unwrap().is_some());

    let sent = a
        .engine
        .send_group_text("g1", "group hi", "", 0, &opts("gm1", 2))
        .unwrap();
    deliver(&sent, &b, "dev-a");
    assert_eq!(
        b.store.get_message("gm1").unwrap().unwrap().text,
        "group hi"
    );

    // B 已读回执 → A 侧 read=1;B 回应 → A 侧 reactions 更新。
    let read = b.engine.mark_read("g1").unwrap();
    deliver(&read, &a, "dev-b");
    assert!(a.store.get_message("gm1").unwrap().unwrap().read);
    let react = b.engine.set_reaction("g1", "gm1", "👍").unwrap();
    deliver(&react, &a, "dev-b");
    assert_eq!(
        a.store.get_message("gm1").unwrap().unwrap().reactions,
        vec![("dev-b".to_string(), "👍".to_string())]
    );
}

#[test]
fn edit_message_syncs() {
    let a = node("dev-a", &[("dev-b", false)]);
    let b = node("dev-b", &[("dev-a", false)]);
    let sent = a
        .engine
        .send_text("dev-b", "v1", "", 0, &opts("ed1", 1))
        .unwrap();
    deliver(&sent, &b, "dev-a");
    let edited = a.engine.edit_message("ed1", "v2", "").unwrap();
    assert_eq!(edited.ok, Some(true));
    deliver(&edited, &b, "dev-a");
    let m = b.store.get_message("ed1").unwrap().unwrap();
    assert_eq!(m.text, "v2");
    assert!(m.edited);
}

#[test]
fn unknown_peer_incoming_rejected() {
    let b = node("dev-b", &[]);
    let env = Envelope {
        id: "e".into(),
        payload: Some(Payload::Hello(Hello::default())),
        present: 0,
        unknown: Vec::new(),
    };
    assert!(b.engine.handle_incoming("dev-x", &env).is_err());
}
