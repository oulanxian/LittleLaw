//! 阶段 4 sync 金标:Dart 生成的信封/op payload 字节在 Rust 侧
//! 解码→重编码逐字节一致;场景期望由 tests/sync.rs 行为测试覆盖,
//! 这里校验场景清单完整(防生成器悄悄丢场景)。

use llcore::json::{self, Value};
use llcore::proto::{
    ChatDeleted, ChatMessage, Envelope, GroupSync, ProfileUpdate, ReactionUpdate, ReadReceipt,
};
use llcore::util::hex_decode;

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/sync_vectors.json"
    );
    json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn golden_envelopes_roundtrip_byte_exact() {
    let v = vectors();
    let envelopes = v.get("envelopes").unwrap().as_array().unwrap();
    assert!(envelopes.len() >= 25, "envelopes={}", envelopes.len());
    for e in envelopes {
        let name = e.get("name").unwrap().as_str().unwrap();
        let bytes = hex_decode(e.get("hex").unwrap().as_str().unwrap()).unwrap();
        let decoded =
            Envelope::decode(&bytes).unwrap_or_else(|err| panic!("{name}: decode failed: {err}"));
        assert_eq!(decoded.encode(), bytes, "{name}: re-encode differs");
        // fields.id 与解码一致。
        if let Some(id) = e
            .get("fields")
            .and_then(|f| f.get("id"))
            .and_then(|x| x.as_str())
        {
            assert_eq!(decoded.id, id, "{name}: id");
        }
    }
}

#[test]
fn golden_op_payloads_roundtrip_byte_exact() {
    let v = vectors();
    let payloads = v.get("opPayloads").unwrap().as_array().unwrap();
    assert!(payloads.len() >= 18, "opPayloads={}", payloads.len());
    for p in payloads {
        let name = p.get("name").unwrap().as_str().unwrap();
        let ty = p.get("type").unwrap().as_str().unwrap();
        let bytes = hex_decode(p.get("hex").unwrap().as_str().unwrap()).unwrap();
        let reencoded = match ty {
            "msg" => ChatMessage::decode(&bytes).unwrap().encode(),
            "delete" | "clear" => ChatDeleted::decode(&bytes).unwrap().encode(),
            "group" => GroupSync::decode(&bytes).unwrap().encode(),
            "receipt" => ReadReceipt::decode(&bytes).unwrap().encode(),
            "reaction" => ReactionUpdate::decode(&bytes).unwrap().encode(),
            "profile" => ProfileUpdate::decode(&bytes).unwrap().encode(),
            // noop 存储形态为空 payload。
            "noop" => {
                assert!(bytes.is_empty(), "{name}: noop payload must be empty");
                Vec::new()
            }
            other => panic!("{name}: unknown op type {other}"),
        };
        assert_eq!(reencoded, bytes, "{name} ({ty}): re-encode differs");
    }
}

#[test]
fn golden_scenarios_present() {
    let v = vectors();
    let scenarios = v.get("scenarios").unwrap().as_array().unwrap();
    let names: Vec<&str> = scenarios
        .iter()
        .map(|s| s.get("name").unwrap().as_str().unwrap())
        .collect();
    for required in [
        "cursor_contiguous_prefix_gap",
        "duplicate_op_dedup",
        "epoch_first_record_no_reset",
        "epoch_change_resets_cursors",
        "epoch_zero_or_negative_legacy_ignored",
        "lamport_observe_next",
        "tombstone_no_resurrect",
        "expired_delete_ops_since_noop",
    ] {
        assert!(
            names.iter().any(|n| n.contains(required) || *n == required),
            "missing scenario {required}; have {names:?}"
        );
    }
}
