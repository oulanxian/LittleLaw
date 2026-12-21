//! 阶段 3 store 测试:旧库直读(Dart 样本)/老 schema 升级/CRUD 语义。
//! 样本由 core/tool/gen_store_sample.dart 用现版 Dart Store 生成。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use llcore::store::{Group, Message, Op, Peer, Store};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_db(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "llcore-store-test-{}-{name}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("littlelaw.db")
}

fn peer(id: &str) -> Peer {
    Peer {
        device_id: id.into(),
        device_name: format!("name-{id}"),
        platform: "android".into(),
        cert_fingerprint: "ff".repeat(32),
        token: format!("token-{id}"),
        paired_at_ms: 1700000000000,
        ..Peer::default()
    }
}

fn msg(id: &str, conv: &str, sender: &str, lamport: i64, at: i64) -> Message {
    Message {
        msg_id: id.into(),
        conv_id: conv.into(),
        sender_id: sender.into(),
        lamport,
        created_at_ms: at,
        text: format!("text-{id}"),
        ..Message::default()
    }
}

// ---------------------------------------------------------- 旧库直读

#[test]
fn dart_sample_db_reads_and_migration_idempotent() {
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/store_sample.db");
    let path = temp_db("sample");
    std::fs::copy(&sample, &path).unwrap();
    // 样本时间戳随入库时间老化:打开前把墓碑/过期 op 的相对时间刷新
    // 到"现在",断言不依赖样本生成日期。
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let now = llcore::store::now_ms();
        conn.execute(
            "UPDATE deleted_msgs SET at_ms=? WHERE msg_id='m-del'",
            [now],
        )
        .unwrap();
        conn.execute(
            "UPDATE ops SET created_ms=? WHERE peer_id='dev-aaa' AND pseq=2",
            [now - 49 * 3600 * 1000],
        )
        .unwrap();
        conn.execute(
            "UPDATE ops SET created_ms=? WHERE NOT (peer_id='dev-aaa' AND pseq=2)",
            [now],
        )
        .unwrap();
    }

    let conv = "dev-aaa:dev-self";
    for round in 0..2 {
        // 第二轮重开:迁移幂等,数据不变。
        let store = Store::open(&path).unwrap();
        store.set_self_device_id("dev-self");

        let a = store.get_peer("dev-aaa").unwrap().unwrap();
        assert_eq!(a.device_name, "Alice 手机");
        assert_eq!(a.device_model, "Xiaomi 13");
        assert!(!a.is_self_device);
        assert_eq!(a.last_host.as_deref(), Some("192.168.1.10"));
        assert_eq!(a.last_port, Some(50051));
        assert_eq!(a.my_applied_seq, 3);
        assert_eq!(a.peer_applied_seq, 2);
        assert_eq!(a.peer_epoch, 424242);
        assert_eq!(a.cert_der_base64, "Q0VSVA==");
        let b = store.get_peer("dev-bbb").unwrap().unwrap();
        assert!(b.is_self_device);
        assert_eq!(store.self_peers().unwrap().len(), 1);
        assert_eq!(store.max_issued_seq("dev-aaa").unwrap(), 3);
        assert_eq!(store.max_issued_seq("dev-bbb").unwrap(), 1);

        let messages = store.list_messages(conv, 200, None, None).unwrap();
        let ids: Vec<&str> = messages.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(ids, ["m1", "m2", "m3", "m4", "m6"], "round {round}");
        assert_eq!(
            messages[0].reactions,
            vec![("dev-self".to_string(), "👍".to_string())]
        );
        assert_eq!(messages[1].text, r"100%_done \ path");
        assert!(messages[1].read);
        assert_eq!(messages[2].kind, Message::KIND_IMAGE);
        assert_eq!(messages[2].file_name.as_deref(), Some("photo_100%.jpg"));
        assert_eq!(messages[2].album_id, "album-1");
        assert!(messages[2].spoiler);
        assert_eq!(messages[3].duration_ms, 3200);
        assert_eq!(messages[3].send_state, Message::SEND_QUEUED);
        assert_eq!(messages[3].expire_after_sec, 60);
        assert!(messages[3].edited);
        assert_eq!(messages[4].kind, Message::KIND_SYSTEM);

        // 墓碑:m-del 不可复活;远古墓碑已被打开时 GC(可重新插入)。
        assert!(!store
            .insert_message(&msg("m-del", conv, "dev-aaa", 6, 1700000070000))
            .unwrap());
        if round == 0 {
            assert!(store
                .insert_message(&msg("m-ancient", conv, "dev-aaa", 7, 1700000080000))
                .unwrap());
            store
                .delete_messages(conv, &["m-ancient".to_string()])
                .unwrap();
        }

        // ops:过期 delete 以 noop 占位,其余原样。
        let ops = store.ops_since("dev-aaa", 0).unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0].seq, 1);
        assert_eq!(ops[0].op_type, Op::TYPE_MSG);
        assert_eq!(ops[0].payload, [1, 2, 3]);
        assert_eq!(ops[1].seq, 2);
        assert_eq!(ops[1].op_type, Op::TYPE_NOOP);
        assert!(ops[1].payload.is_empty());
        assert_eq!(ops[2].op_type, Op::TYPE_CLEAR);
        assert_eq!(ops[2].payload, [7, 7]);

        // 群与收件人(不含本机)。
        let g = store.get_group("grp1").unwrap().unwrap();
        assert_eq!(g.name, "家庭群");
        assert_eq!(g.member_ids.len(), 3);
        let mut recipients = store.group_recipients("grp1").unwrap();
        recipients.sort();
        assert_eq!(recipients, ["dev-aaa", "dev-bbb"]);

        // unpair outbox 只剩幽灵(A 的已被 upsert 副作用清掉)。
        let outbox = store.unpair_outbox().unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].device_id, "dev-ghost");
        assert_eq!(outbox[0].last_host.as_deref(), Some("192.168.1.99"));

        // localEpoch 持久化且稳定;lamport 水位接续样本(22 起)。
        let epoch = store.local_epoch().unwrap();
        assert!(epoch > 0 && epoch < (1i64 << 62));
        assert_eq!(store.local_epoch().unwrap(), epoch);
        if round == 0 {
            assert_eq!(store.next_lamport(conv).unwrap(), 22);
        }

        // 摘要:convAB 最后一条为 m6(lamport 5),未读 = m1+m3。
        let summaries = store.conversation_summaries("dev-self").unwrap();
        let s = summaries.iter().find(|s| s.conv_id == conv).unwrap();
        assert_eq!(s.kind, Message::KIND_SYSTEM);
        assert_eq!(s.unread, 2);
        let gs = summaries.iter().find(|s| s.conv_id == "g:grp1").unwrap();
        assert_eq!(gs.text, "群里一条");
        assert_eq!(gs.unread, 1);

        store.checkpoint().unwrap();
    }
}

// -------------------------------------------------------- 老 schema 升级

#[test]
fn legacy_schema_upgrade_backfills_pseq_and_next_op_seq() {
    let path = temp_db("legacy");
    {
        // 手工建最早版 schema:peers 无 device_model/is_self/next_op_seq/
        // cert_der/pending_unpair/peer_epoch;messages 无 file_sha256 等
        // 增量列;ops 无 created_ms/pseq;unpair_outbox 无 host/port。
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE peers (
              device_id TEXT PRIMARY KEY, device_name TEXT NOT NULL,
              platform TEXT NOT NULL, cert_fingerprint TEXT NOT NULL,
              token TEXT NOT NULL, last_host TEXT, last_port INTEGER,
              paired_at_ms INTEGER NOT NULL, last_seen_ms INTEGER,
              my_applied_seq INTEGER NOT NULL DEFAULT 0,
              peer_applied_seq INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE conversations (
              conv_id TEXT PRIMARY KEY, peer_id TEXT NOT NULL,
              created_at_ms INTEGER NOT NULL);
            CREATE TABLE messages (
              msg_id TEXT PRIMARY KEY, conv_id TEXT NOT NULL,
              sender_id TEXT NOT NULL, lamport INTEGER NOT NULL,
              created_at_ms INTEGER NOT NULL, kind INTEGER NOT NULL,
              text TEXT NOT NULL DEFAULT '', file_id TEXT, file_name TEXT,
              file_size INTEGER, file_path TEXT,
              file_state INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE ops (
              seq INTEGER PRIMARY KEY AUTOINCREMENT, peer_id TEXT NOT NULL,
              type TEXT NOT NULL, payload BLOB NOT NULL);
            CREATE TABLE groups (
              group_id TEXT PRIMARY KEY, name TEXT NOT NULL,
              created_at_ms INTEGER NOT NULL);
            CREATE TABLE group_members (
              group_id TEXT NOT NULL, device_id TEXT NOT NULL,
              PRIMARY KEY (group_id, device_id));
            CREATE TABLE unpair_outbox (
              device_id TEXT PRIMARY KEY, cert_fingerprint TEXT NOT NULL,
              token TEXT NOT NULL, created_ms INTEGER NOT NULL);
            CREATE TABLE lamport_watermarks (
              conv_id TEXT PRIMARY KEY, next INTEGER NOT NULL);
            CREATE TABLE deleted_msgs (
              msg_id TEXT PRIMARY KEY, at_ms INTEGER NOT NULL);
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO peers VALUES ('p1','P1','ios','aa','t1',NULL,NULL,1000,NULL,0,0);
            INSERT INTO peers VALUES ('p2','P2','ios','bb','t2',NULL,NULL,1000,NULL,0,0);
            INSERT INTO messages VALUES ('old1','p1:self','p1',1,1000,0,'旧消息',NULL,NULL,NULL,NULL,0);
            INSERT INTO ops (peer_id,type,payload) VALUES ('p1','msg',X'01');
            INSERT INTO ops (peer_id,type,payload) VALUES ('p2','msg',X'02');
            INSERT INTO ops (peer_id,type,payload) VALUES ('p1','msg',X'03');
            INSERT INTO ops (peer_id,type,payload) VALUES ('p1','delete',X'04');
            ",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    // pseq 按 peer 回填 1..n(全局 seq 序),next_op_seq = MAX(pseq)。
    let ops = store.ops_since("p1", 0).unwrap();
    assert_eq!(
        ops.iter().map(|o| o.seq).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(ops[2].op_type, Op::TYPE_DELETE);
    // created_ms 回填 0:过期判定要求 created>0,老 delete 不变 noop。
    assert_eq!(store.max_issued_seq("p1").unwrap(), 3);
    assert_eq!(store.max_issued_seq("p2").unwrap(), 1);
    // 续号不复用。
    assert_eq!(store.append_op("p1", Op::TYPE_MSG, &[9]).unwrap(), 4);
    // 增量列默认值。
    let m = store.get_message("old1").unwrap().unwrap();
    assert_eq!(m.text, "旧消息");
    assert_eq!(m.duration_ms, 0);
    assert!(!m.read);
    assert!(m.reactions.is_empty());
    let p = store.get_peer("p1").unwrap().unwrap();
    assert_eq!(p.device_model, "");
    assert_eq!(p.cert_der_base64, "");
    assert_eq!(p.peer_epoch, 0);
    drop(store);
    // 重开幂等:pseq 不再回填,序号继续。
    let store = Store::open(&path).unwrap();
    assert_eq!(store.append_op("p1", Op::TYPE_MSG, &[10]).unwrap(), 5);
    assert_eq!(store.ops_since("p1", 0).unwrap().len(), 5);
}

#[test]
fn migration_dedups_ops_and_gcs_tombstones() {
    let path = temp_db("dedup");
    {
        // 先用现版建库,再手工塞重复 (peer,pseq) 行需要先删唯一索引,
        // 模拟唯一索引引入前的历史脏数据。
        let store = Store::open(&path).unwrap();
        store.upsert_peer(&peer("p1")).unwrap();
        store.append_op("p1", Op::TYPE_MSG, &[1]).unwrap();
        store.checkpoint().unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_ops_peer_pseq;
             INSERT INTO ops (peer_id,pseq,type,payload,created_ms)
               VALUES ('p1',1,'msg',X'FF',1000);
             INSERT INTO deleted_msgs VALUES ('ancient', 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let ops = store.ops_since("p1", 0).unwrap();
    assert_eq!(ops.len(), 1, "每 (peer,pseq) 只留 max seq 一行");
    assert_eq!(ops[0].payload, [0xFF]);
    // 远古墓碑 GC 后可插入。
    assert!(store
        .insert_message(&msg("ancient", "c", "p1", 1, 1000))
        .unwrap());
}

// ------------------------------------------------------------ CRUD 语义

#[test]
fn upsert_peer_preservation_rules() {
    let store = Store::open_in_memory().unwrap();
    let mut p = peer("p1");
    p.is_self_device = true;
    p.last_host = Some("10.0.0.1".into());
    p.last_port = Some(1111);
    p.cert_der_base64 = "Q0VSVA==".into();
    p.my_applied_seq = 5;
    p.peer_applied_seq = 6;
    store.upsert_peer(&p).unwrap();
    store.set_peer_epoch("p1", 777).unwrap();
    store.queue_unpair_notice(&p).unwrap();
    assert_eq!(store.unpair_outbox().unwrap().len(), 1);

    // 冲突更新:is_self 粘性、host/port COALESCE、cert_der 空保留、
    // 游标/纪元不被覆盖、unpair_outbox 副作用清除。
    let mut q = peer("p1");
    q.device_name = "新名字".into();
    q.my_applied_seq = 0;
    q.peer_applied_seq = 0;
    store.upsert_peer(&q).unwrap();
    let got = store.get_peer("p1").unwrap().unwrap();
    assert_eq!(got.device_name, "新名字");
    assert!(got.is_self_device, "is_self 粘性");
    assert_eq!(got.last_host.as_deref(), Some("10.0.0.1"));
    assert_eq!(got.last_port, Some(1111));
    assert_eq!(got.cert_der_base64, "Q0VSVA==");
    assert_eq!(got.my_applied_seq, 5, "冲突不更新游标");
    assert_eq!(got.peer_applied_seq, 6);
    assert_eq!(got.peer_epoch, 777);
    assert!(store.unpair_outbox().unwrap().is_empty());

    // 非空 cert_der / host 覆盖;set_self_device 可取消。
    q.cert_der_base64 = "TkVX".into();
    q.last_host = Some("10.0.0.2".into());
    store.upsert_peer(&q).unwrap();
    let got = store.get_peer("p1").unwrap().unwrap();
    assert_eq!(got.cert_der_base64, "TkVX");
    assert_eq!(got.last_host.as_deref(), Some("10.0.0.2"));
    store.set_self_device("p1", false).unwrap();
    assert!(!store.is_self_device("p1").unwrap());
    store.update_peer_name("p1", "").unwrap();
    assert_eq!(store.get_peer("p1").unwrap().unwrap().device_name, "新名字");
}

#[test]
fn message_tombstone_scoping_and_pagination() {
    let store = Store::open_in_memory().unwrap();
    // 同 lamport 并发消息:三元组游标分页不漏不重。
    for (id, at) in [("a", 100), ("b", 100), ("c", 200), ("d", 200)] {
        assert!(store.insert_message(&msg(id, "conv", "p1", 5, at)).unwrap());
    }
    assert!(!store.insert_message(&msg("a", "conv", "p1", 5, 100)).unwrap());
    let page1 = store.list_messages("conv", 2, None, None).unwrap();
    assert_eq!(
        page1.iter().map(|m| m.msg_id.as_str()).collect::<Vec<_>>(),
        ["c", "d"]
    );
    let oldest = &page1[0];
    let page2 = store
        .list_messages(
            "conv",
            2,
            Some((oldest.lamport, oldest.created_at_ms, &oldest.msg_id)),
            None,
        )
        .unwrap();
    assert_eq!(
        page2.iter().map(|m| m.msg_id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );

    // 墓碑作用域:删其他会话的消息不写墓碑;删不存在的写墓碑。
    store
        .insert_message(&msg("x", "other", "p1", 1, 100))
        .unwrap();
    store
        .delete_messages("conv", &["x".into(), "ghost".into(), "a".into()])
        .unwrap();
    assert!(store.get_message("x").unwrap().is_some(), "跨会话不删");
    assert!(store.get_message("a").unwrap().is_none());
    assert!(
        !store.insert_message(&msg("ghost", "conv", "p1", 6, 300)).unwrap(),
        "删除先于消息到达:墓碑挡迟到投递"
    );
    assert!(!store.insert_message(&msg("a", "conv", "p1", 5, 100)).unwrap());

    // clear 保留会话行语义 + 全部进墓碑;delete 返回被删并清墓碑(可选)。
    store.ensure_conversation("conv", "p1").unwrap();
    store.clear_conversation("conv", false).unwrap();
    assert!(store.list_messages("conv", 10, None, None).unwrap().is_empty());
    assert!(!store.insert_message(&msg("b", "conv", "p1", 5, 100)).unwrap());
    store
        .insert_message(&msg("y", "conv2", "p1", 1, 100))
        .unwrap();
    let removed = store.delete_conversation("conv2", true).unwrap();
    assert_eq!(removed.len(), 1);
    assert!(
        store.insert_message(&msg("y", "conv2", "p1", 1, 100)).unwrap(),
        "purgeTombstones 后可重投"
    );
}

#[test]
fn lamport_watermark_and_read_reaction_search() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.next_lamport("c").unwrap(), 1);
    assert_eq!(store.next_lamport("c").unwrap(), 2);
    // 对端高号消息抬升分配;删除高号后水位不回退。
    store.insert_message(&msg("hi", "c", "p1", 50, 100)).unwrap();
    assert_eq!(store.next_lamport("c").unwrap(), 51);
    store.delete_messages("c", &["hi".into()]).unwrap();
    assert_eq!(store.next_lamport("c").unwrap(), 52);
    store.observe_lamport("c", 100).unwrap();
    assert_eq!(store.next_lamport("c").unwrap(), 101);
    store.observe_lamport("c", -5).unwrap();
    assert_eq!(store.next_lamport("c").unwrap(), 102);

    // markRead 作者过滤 + 分块(>500)。
    let mut ids = Vec::new();
    for i in 0..600 {
        let id = format!("m{i}");
        store
            .insert_message(&msg(&id, "c2", if i % 2 == 0 { "p1" } else { "p2" }, i, i))
            .unwrap();
        ids.push(id);
    }
    assert_eq!(store.unread_incoming("c2", "self").unwrap().len(), 600);
    assert_eq!(store.mark_read(&ids, &["p1".into()]).unwrap(), 300);
    // updatedRows 计命中行数(已读行重复置 1 也计),与 Dart 一致。
    assert_eq!(store.mark_read_by_ids(&ids).unwrap(), 600);
    assert!(store.unread_incoming("c2", "self").unwrap().is_empty());
    assert_eq!(store.mark_read(&[], &["p1".into()]).unwrap(), 0);

    // reaction JSON 合并/幂等/移除。
    store.update_reaction("m0", "dev1", "👍").unwrap();
    store.update_reaction("m0", "dev2", "❤️").unwrap();
    store.update_reaction("m0", "dev1", "👍").unwrap();
    store.update_reaction("m0", "dev1", "😂").unwrap();
    let m = store.get_message("m0").unwrap().unwrap();
    assert_eq!(
        m.reactions,
        vec![
            ("dev1".to_string(), "😂".to_string()),
            ("dev2".to_string(), "❤️".to_string())
        ]
    );
    store.update_reaction("m0", "dev1", "").unwrap();
    store.update_reaction("missing", "dev1", "👍").unwrap();
    assert_eq!(
        store.get_message("m0").unwrap().unwrap().reactions.len(),
        1
    );

    // LIKE 转义:% _ \ 按字面匹配。
    let mut special = msg("sp", "c3", "p1", 1, 100);
    special.text = r"100%_done \ path".into();
    special.file_name = Some("a_b%c.txt".into());
    special.kind = Message::KIND_FILE;
    store.insert_message(&special).unwrap();
    store.insert_message(&msg("plain", "c3", "p1", 2, 200)).unwrap();
    assert_eq!(store.search_messages("100%_", 10).unwrap().len(), 1);
    assert_eq!(store.search_messages("%", 10).unwrap().len(), 1);
    assert_eq!(store.search_messages("_", 10).unwrap().len(), 1);
    assert_eq!(store.search_messages(r"\", 10).unwrap().len(), 1);
    assert!(store.search_messages("  ", 10).unwrap().is_empty());
    assert_eq!(
        store.find_message_by_file_id("none", None).unwrap(),
        None
    );
}

#[test]
fn ops_append_compact_and_cursor_clamp() {
    let store = Store::open_in_memory().unwrap();
    // peer 不存在:报错回滚,不烧序号。
    assert!(store.append_op("ghost", Op::TYPE_MSG, &[1]).is_err());
    store.upsert_peer(&peer("p1")).unwrap();
    store.upsert_peer(&peer("p2")).unwrap();
    assert_eq!(store.append_op("p1", Op::TYPE_MSG, &[1]).unwrap(), 1);
    assert_eq!(store.append_op("p2", Op::TYPE_MSG, &[2]).unwrap(), 1);
    assert_eq!(store.append_op("p1", Op::TYPE_DELETE, &[3]).unwrap(), 2);
    assert_eq!(store.clamp_peer_cursor("p1", 999).unwrap(), 2);
    assert_eq!(store.clamp_peer_cursor("p1", -1).unwrap(), 0);
    // compact 钳制:超大游标只删已发部分;之后序号不复用。
    store.compact_ops("p1", 1 << 62).unwrap();
    assert!(store.ops_since("p1", 0).unwrap().is_empty());
    assert_eq!(store.append_op("p1", Op::TYPE_MSG, &[4]).unwrap(), 3);
    store.compact_ops("p1", 0).unwrap();
    assert_eq!(store.ops_since("p1", 2).unwrap().len(), 1);
}

#[test]
fn groups_replace_members_and_recipients() {
    let store = Store::open_in_memory().unwrap();
    store.set_self_device_id("self");
    store.upsert_peer(&peer("p1")).unwrap();
    let g = Group {
        id: "g1".into(),
        name: "群".into(),
        created_at_ms: 1000,
        member_ids: vec!["self".into(), "p1".into(), "unpaired".into()],
    };
    store.insert_group(&g).unwrap();
    assert_eq!(store.group_recipients("g1").unwrap(), ["p1"]);
    // 全量替换成员。
    let g2 = Group {
        member_ids: vec!["self".into()],
        name: "新群名".into(),
        ..g.clone()
    };
    store.insert_group(&g2).unwrap();
    let got = store.get_group("g1").unwrap().unwrap();
    assert_eq!(got.name, "新群名");
    assert_eq!(got.member_ids, ["self"]);
    store.remove_from_all_groups("self").unwrap();
    assert!(store.get_group("g1").unwrap().unwrap().member_ids.is_empty());
    // deleteGroup 不动 ops。
    store.append_op("p1", Op::TYPE_GROUP, &[1]).unwrap();
    store
        .insert_message(&msg("gm", "g:g1", "p1", 1, 100))
        .unwrap();
    store.delete_group("g1", false).unwrap();
    assert!(store.get_group("g1").unwrap().is_none());
    assert!(store.get_message("gm").unwrap().is_none());
    assert_eq!(store.ops_since("p1", 0).unwrap().len(), 1);
    assert_eq!(Store::conv_id_for("b", "a"), "a:b");
    assert_eq!(Group::conv_id_of("g1"), "g:g1");
}

#[test]
fn summaries_bare_column_max_and_unread() {
    let store = Store::open_in_memory().unwrap();
    // lamport 并列:每会话只一行(MAX 裸列语义取 max 行之一)。
    store.insert_message(&msg("s1", "c1", "p1", 5, 100)).unwrap();
    store.insert_message(&msg("s2", "c1", "self", 5, 300)).unwrap();
    store.insert_message(&msg("s3", "c1", "p1", 3, 999)).unwrap();
    store.insert_message(&msg("t1", "c2", "p2", 1, 200)).unwrap();
    let summaries = store.conversation_summaries("self").unwrap();
    assert_eq!(summaries.len(), 2);
    let c1 = summaries.iter().find(|s| s.conv_id == "c1").unwrap();
assert!(
        c1.at_ms == 100 || c1.at_ms == 300,
        "取 MAX(lamport) 并列行之一,非最大时间 999,got {}",
        c1.at_ms
    );
    assert_eq!(c1.unread, 2);
// 按 atMs 降序(c2 atMs=200;并列行取 100 时 c2 在前)。
    assert!(summaries[0].at_ms >= summaries[1].at_ms);
}

#[test]
fn local_epoch_lazy_persist() {
    let path = temp_db("epoch");
    let epoch = {
        let store = Store::open(&path).unwrap();
        let e = store.local_epoch().unwrap();
        assert!(e > 0 && e < (1i64 << 62));
        e
    };
    let store = Store::open(&path).unwrap();
    assert_eq!(store.local_epoch().unwrap(), epoch);
}
