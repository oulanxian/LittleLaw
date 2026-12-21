//! store 层(阶段 3):SQLite 持久层,与 Dart `core/lib/src/store/store.dart`
//! 逐项对齐——同一 DB 文件(littlelaw.db)可被 Dart 现版与 Rust 版互读,
//! 基础 DDL + 增量迁移的顺序/回填/SQL 原样复刻,不直接建最终 schema,
//! 保证任意历史版本的老库在两边打开结果一致。
//!
//! 并发模型:Dart 侧 package:sqlite3 同步单连接;Rust 侧单连接 +
//! Mutex,方法均为 &self 同步调用,语义等价(无连接池、无异步)。
//! 时间戳取系统毫秒,与 Dart DateTime.now().millisecondsSinceEpoch 一致。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};

use crate::error::{Error, Result};
use crate::json::{self, Value};

fn store_err(e: rusqlite::Error) -> Error {
    Error::Store(e.to_string())
}

trait Sql<T> {
    fn sql(self) -> Result<T>;
}
impl<T> Sql<T> for std::result::Result<T, rusqlite::Error> {
    fn sql(self) -> Result<T> {
        self.map_err(store_err)
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 已配对(可信)设备。字段与 Dart Peer 一一对应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub cert_fingerprint: String,
    /// 共享会话令牌(hex),配对时协商。
    pub token: String,
    /// 机型,如 "Xiaomi 13" / "iPhone 17 Pro Max"。
    pub device_model: String,
    /// 是否是"我的设备"(同一用户的其他设备,消息全量镜像)。
    pub is_self_device: bool,
    pub last_host: Option<String>,
    pub last_port: Option<i64>,
    pub paired_at_ms: i64,
    pub last_seen_ms: Option<i64>,
    /// 我已应用到本地的、来自对方 ops 的最大 seq(我发给对方的 Hello 游标)。
    pub my_applied_seq: i64,
    /// 对方已应用的、我的 ops 的最大 seq(对方 Hello/Ack 回报,用于 ops 压缩)。
    pub peer_applied_seq: i64,
    /// 对端序号纪元(Hello.epoch)。0 = 尚未见过;变化说明对端已重装/
    /// 清库、序号空间重置,双向游标须清零重放。
    pub peer_epoch: i64,
    /// 对端证书 DER(base64)。E2E 密钥派生与配对确认验签用;老数据可能为空。
    pub cert_der_base64: String,
}

impl Default for Peer {
    fn default() -> Self {
        Peer {
            device_id: String::new(),
            device_name: String::new(),
            platform: String::new(),
            cert_fingerprint: String::new(),
            token: String::new(),
            device_model: String::new(),
            is_self_device: false,
            last_host: None,
            last_port: None,
            paired_at_ms: 0,
            last_seen_ms: None,
            my_applied_seq: 0,
            peer_applied_seq: 0,
            peer_epoch: 0,
            cert_der_base64: String::new(),
        }
    }
}

/// 聊天消息(两端内容一致;file_path/file_state 为本端簿记,不同步)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub msg_id: String,
    pub conv_id: String,
    pub sender_id: String,
    pub lamport: i64,
    pub created_at_ms: i64,
    pub kind: i64,
    pub text: String,
    pub file_id: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<i64>,
    pub file_sha256: Option<String>,
    pub file_path: Option<String>,
    pub file_state: i64,
    /// 语音时长(kind=4)。
    pub duration_ms: i64,
    /// 语义按行区分:sender=自己 → 对方已读;sender=他人 → 我已读(回执已发)。
    pub read: bool,
    /// 表情回应:device_id → emoji(插入序保留,与 Dart Map/jsonEncode 一致)。
    pub reactions: Vec<(String, String)>,
    /// 本端发送状态(仅自己发的消息,不同步)。
    pub send_state: i64,
    /// 富文本实体 JSON(空=纯文本;正文 text 始终纯文本可读)。
    pub entities: String,
    /// 阅后即焚秒数(0=不焚)。
    pub expire_after_sec: i64,
    /// 相册分组 ID(空=单图)。
    pub album_id: String,
    /// 媒体剧透模糊。
    pub spoiler: bool,
    /// 是否被编辑过。
    pub edited: bool,
}

impl Message {
    pub const KIND_TEXT: i64 = 0;
    pub const KIND_IMAGE: i64 = 1;
    pub const KIND_FILE: i64 = 2;
    pub const KIND_VIDEO: i64 = 3;
    pub const KIND_VOICE: i64 = 4;
    /// 本地系统提示(解绑墓碑等,不同步)。
    pub const KIND_SYSTEM: i64 = 5;

    /// 该类型是否携带文件本体(图片/文件/视频/语音)。
    pub fn has_file_payload(kind: i64) -> bool {
        matches!(
            kind,
            Self::KIND_IMAGE | Self::KIND_FILE | Self::KIND_VIDEO | Self::KIND_VOICE
        )
    }

    pub const FILE_STATE_NONE: i64 = 0;
    pub const FILE_STATE_PENDING: i64 = 1;
    pub const FILE_STATE_TRANSFERRING: i64 = 2;
    pub const FILE_STATE_DONE: i64 = 3;
    pub const FILE_STATE_FAILED: i64 = 4;

    /// 本端发送状态:0=已送达 1=发送中 2=失败(终态) 3=已入队待投递。
    pub const SEND_OK: i64 = 0;
    pub const SEND_SENDING: i64 = 1;
    pub const SEND_FAILED: i64 = 2;
    pub const SEND_QUEUED: i64 = 3;
}

impl Default for Message {
    fn default() -> Self {
        Message {
            msg_id: String::new(),
            conv_id: String::new(),
            sender_id: String::new(),
            lamport: 0,
            created_at_ms: 0,
            kind: 0,
            text: String::new(),
            file_id: None,
            file_name: None,
            file_size: None,
            file_sha256: None,
            file_path: None,
            file_state: 0,
            duration_ms: 0,
            read: false,
            reactions: Vec::new(),
            send_state: 0,
            entities: String::new(),
            expire_after_sec: 0,
            album_id: String::new(),
            spoiler: false,
            edited: false,
        }
    }
}

/// 本端产生的变更操作(同步协议核心)。append-only,对端 ACK 后压缩。
/// seq 暴露的是 per-peer 序号(pseq),非全局 rowid。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub seq: i64,
    pub peer_id: String,
    pub op_type: String,
    /// protobuf 序列化的 ChatMessage / ChatDeleted。
    pub payload: Vec<u8>,
}

impl Op {
    pub const TYPE_MSG: &'static str = "msg";
    pub const TYPE_DELETE: &'static str = "delete";
    pub const TYPE_CLEAR: &'static str = "clear";
    pub const TYPE_GROUP: &'static str = "group";
    pub const TYPE_REACTION: &'static str = "reaction";
    pub const TYPE_RECEIPT: &'static str = "receipt";
    pub const TYPE_PROFILE: &'static str = "profile";
    /// 过期墓碑占位:让对端游标可推进。
    pub const TYPE_NOOP: &'static str = "noop";
}

/// 群聊。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub created_at_ms: i64,
    /// 全部成员设备 ID(含创建者本机)。
    pub member_ids: Vec<String>,
}

impl Group {
    /// 会话 ID(消息表用)。
    pub fn conv_id_of(group_id: &str) -> String {
        format!("g:{group_id}")
    }
}

/// 会话摘要(最近会话列表)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvSummary {
    /// 'g:<id>' 或 'devA:devB'。
    pub conv_id: String,
    /// 最后一条消息类型。
    pub kind: i64,
    pub text: String,
    pub file_name: Option<String>,
    pub at_ms: i64,
    pub sender_id: String,
    pub unread: i64,
}

struct Inner {
    conn: Connection,
    local_epoch: Option<i64>,
    self_id: String,
}

/// SQLite 持久层。同步协议见 sync 层(阶段 4)。
pub struct Store {
    inner: Mutex<Inner>,
}

impl Store {
    /// 打开(不存在则创建)并迁移。path 为 ":memory:" 时为内存库
    /// (Dart 侧 sqlite3.open 同样支持,测试用)。
    pub fn open(path: &Path) -> Result<Store> {
        let conn = Connection::open(path).sql()?;
        Self::from_conn(conn)
    }

    pub fn open_in_memory() -> Result<Store> {
        let conn = Connection::open_in_memory().sql()?;
        Self::from_conn(conn)
    }

    fn from_conn(conn: Connection) -> Result<Store> {
        conn.execute_batch("PRAGMA journal_mode=WAL;").sql()?;
        conn.execute_batch("PRAGMA foreign_keys=ON;").sql()?;
        migrate(&conn)?;
        Ok(Store {
            inner: Mutex::new(Inner {
                conn,
                local_epoch: None,
                self_id: String::new(),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // 中毒只可能来自持锁 panic;连接状态以 SQLite 自身为准,继续用。
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// WAL 落盘压缩(备份前调用,保证 littlelaw.db 单文件完整)。
    pub fn checkpoint(&self) -> Result<()> {
        self.lock()
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .sql()
    }

    /// 仅供离线引擎立即恢复使用。释放 SQLite 文件锁和 WAL 句柄后
    /// 才能替换数据库；调用方此后必须拒绝业务调用直到重启。
    pub(crate) fn detach_for_restore(&self) -> Result<()> {
        let replacement = Connection::open_in_memory().sql()?;
        let mut inner = self.lock();
        let disk = std::mem::replace(&mut inner.conn, replacement);
        if let Err((disk, err)) = disk.close() {
            inner.conn = disk;
            return Err(err).sql();
        }
        Ok(())
    }

    /// 原子快照到新文件(VACUUM INTO):备份导出用,快照是
    /// 一致单文件,不受并发写入/WAL 残留影响。目标文件须
    /// 不存在(VACUUM INTO 拒绝覆盖),调用方先清临时路径。
    pub fn vacuum_into(&self, path: &std::path::Path) -> Result<()> {
        let escaped = path.to_string_lossy().replace('\'', "''");
        self.lock()
            .conn
            .execute_batch(&format!("VACUUM INTO '{escaped}';"))
            .sql()
    }

    /// 1:1 会话 ID:两个设备 ID 排序拼接,两端计算结果一致。
    pub fn conv_id_for(device_a: &str, device_b: &str) -> String {
        let mut parts = [device_a, device_b];
        parts.sort();
        format!("{}:{}", parts[0], parts[1])
    }

    /// 引擎启动时注入本机设备 ID(群收件人过滤用)。空 = 未注入(全保留)。
    pub fn set_self_device_id(&self, id: &str) {
        self.lock().self_id = id.to_string();
    }
}

/// 显式事务包裹(包内出错自动回滚),与 Dart _tx 一致。
/// 调用方保证不嵌套(SQLite BEGIN 不可重入,Dart 侧同样如此)。
fn tx<T>(conn: &Connection, body: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN").sql()?;
    match body(conn) {
        Ok(r) => {
            conn.execute_batch("COMMIT").sql()?;
            Ok(r)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn migrate(conn: &Connection) -> Result<()> {
    // 基础 DDL 原样复刻 store.dart(10 表 + 3 索引),不直接建最终
    // schema:增量列一律走下方条件 ALTER,老库/新库列序一致。
    conn.execute_batch(
        "
      CREATE TABLE IF NOT EXISTS peers (
        device_id TEXT PRIMARY KEY,
        device_name TEXT NOT NULL,
        platform TEXT NOT NULL,
        cert_fingerprint TEXT NOT NULL,
        token TEXT NOT NULL,
        device_model TEXT NOT NULL DEFAULT '',
        is_self INTEGER NOT NULL DEFAULT 0,
        last_host TEXT,
        last_port INTEGER,
        paired_at_ms INTEGER NOT NULL,
        last_seen_ms INTEGER,
        my_applied_seq INTEGER NOT NULL DEFAULT 0,
        peer_applied_seq INTEGER NOT NULL DEFAULT 0
      );

      CREATE TABLE IF NOT EXISTS conversations (
        conv_id TEXT PRIMARY KEY,
        peer_id TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );

      CREATE TABLE IF NOT EXISTS messages (
        msg_id TEXT PRIMARY KEY,
        conv_id TEXT NOT NULL,
        sender_id TEXT NOT NULL,
        lamport INTEGER NOT NULL,
        created_at_ms INTEGER NOT NULL,
        kind INTEGER NOT NULL,
        text TEXT NOT NULL DEFAULT '',
        file_id TEXT,
        file_name TEXT,
        file_size INTEGER,
        file_sha256 TEXT,
        file_path TEXT,
        file_state INTEGER NOT NULL DEFAULT 0
      );
      CREATE INDEX IF NOT EXISTS idx_messages_conv
        ON messages(conv_id, lamport, msg_id);
      CREATE INDEX IF NOT EXISTS idx_messages_file
        ON messages(file_id);

      CREATE TABLE IF NOT EXISTS ops (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        peer_id TEXT NOT NULL,
        type TEXT NOT NULL,
        payload BLOB NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_ops_peer ON ops(peer_id, seq);
      CREATE TABLE IF NOT EXISTS groups (
        group_id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS group_members (
        group_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        PRIMARY KEY (group_id, device_id)
      );
      CREATE TABLE IF NOT EXISTS unpair_outbox (
        device_id TEXT PRIMARY KEY,
        cert_fingerprint TEXT NOT NULL,
        token TEXT NOT NULL,
        created_ms INTEGER NOT NULL,
        host TEXT,
        port INTEGER
      );
      CREATE TABLE IF NOT EXISTS lamport_watermarks (
        conv_id TEXT PRIMARY KEY,
        next INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS deleted_msgs (
        msg_id TEXT PRIMARY KEY,
        at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      );
    ",
    )
    .sql()?;
    // 轻量迁移:老库补列(已存在则跳过)。整个回填包在一个事务里:
    // 崩溃时整体回滚,不会留下 pseq=0 的 op 导致永不重放(丢数据)。
    // 顺序与回填逻辑严格复刻 store.dart。
    tx(conn, |conn| {
        let mut cols: HashMap<String, HashSet<String>> = HashMap::new();
        let cols_of = |conn: &Connection,
                           cols: &mut HashMap<String, HashSet<String>>,
                           table: &str|
         -> Result<HashSet<String>> {
            if let Some(c) = cols.get(table) {
                return Ok(c.clone());
            }
            let mut stmt = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .sql()?;
            let names = stmt
                .query_map([], |r| r.get::<_, String>("name"))
                .sql()?
                .collect::<std::result::Result<HashSet<_>, _>>()
                .sql()?;
            cols.insert(table.to_string(), names.clone());
            Ok(names)
        };
        macro_rules! add_col {
            ($table:expr, $ddl:expr, $col:expr) => {
                if !cols_of(conn, &mut cols, $table)?.contains($col) {
                    conn.execute_batch($ddl).sql()?;
                    cols.get_mut($table).unwrap().insert($col.to_string());
                }
            };
        }

        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN file_sha256 TEXT",
            "file_sha256"
        );
        add_col!(
            "peers",
            "ALTER TABLE peers ADD COLUMN device_model TEXT NOT NULL DEFAULT ''",
            "device_model"
        );
        add_col!(
            "peers",
            "ALTER TABLE peers ADD COLUMN is_self INTEGER NOT NULL DEFAULT 0",
            "is_self"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN duration_ms INTEGER NOT NULL DEFAULT 0",
            "duration_ms"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN read INTEGER NOT NULL DEFAULT 0",
            "read"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN reactions TEXT NOT NULL DEFAULT '{}'",
            "reactions"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN send_state INTEGER NOT NULL DEFAULT 0",
            "send_state"
        );
        add_col!(
            "ops",
            "ALTER TABLE ops ADD COLUMN created_ms INTEGER NOT NULL DEFAULT 0",
            "created_ms"
        );
        // 解绑出箱补地址:对端离线时解绑,重连后才能主动拨回去补发通知。
        add_col!(
            "unpair_outbox",
            "ALTER TABLE unpair_outbox ADD COLUMN host TEXT",
            "host"
        );
        add_col!(
            "unpair_outbox",
            "ALTER TABLE unpair_outbox ADD COLUMN port INTEGER",
            "port"
        );
        // per-peer 序号列:连续游标协议要求每个对端的 op 序号独立连续,
        // 全局 rowid 会让对端只看到全局序号的子集(天然空洞)。
        if !cols_of(conn, &mut cols, "ops")?.contains("pseq") {
            conn.execute_batch(
                "ALTER TABLE ops ADD COLUMN pseq INTEGER NOT NULL DEFAULT 0",
            )
            .sql()?;
            let rows: Vec<(i64, String)> = {
                let mut stmt = conn
                    .prepare("SELECT seq, peer_id FROM ops ORDER BY seq ASC")
                    .sql()?;
                let mapped = stmt
                    .query_map([], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })
                    .sql()?;
                mapped
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .sql()?
            };
            let mut counters: HashMap<String, i64> = HashMap::new();
            let mut stmt = conn
                .prepare("UPDATE ops SET pseq=? WHERE seq=?")
                .sql()?;
            for (seq, pid) in rows {
                let n = counters.entry(pid).or_insert(0);
                *n += 1;
                stmt.execute(params![*n, seq]).sql()?;
            }
        }
        // per-peer 单调序号计数器:压缩删除旧行后 MAX(pseq)+1 会复用已确认
        // 序号(离线消息拿到小号,对端游标已越过 → 永不重放),必须持久单调。
        if !cols_of(conn, &mut cols, "peers")?.contains("next_op_seq") {
            conn.execute_batch(
                "ALTER TABLE peers ADD COLUMN next_op_seq INTEGER NOT NULL DEFAULT 0",
            )
            .sql()?;
            // 初始化为各 peer 当前最大 pseq(老库回填)。
            let rows: Vec<(String, i64)> = {
                let mut stmt = conn
                    .prepare("SELECT peer_id, MAX(pseq) AS m FROM ops GROUP BY peer_id")
                    .sql()?;
                let mapped = stmt
                    .query_map([], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })
                    .sql()?;
                mapped
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .sql()?
            };
            for (pid, m) in rows {
                conn.execute(
                    "UPDATE peers SET next_op_seq=? WHERE device_id=?",
                    params![m, pid],
                )
                .sql()?;
            }
        }
        add_col!(
            "peers",
            "ALTER TABLE peers ADD COLUMN cert_der TEXT NOT NULL DEFAULT ''",
            "cert_der"
        );
        add_col!(
            "peers",
            "ALTER TABLE peers ADD COLUMN pending_unpair INTEGER NOT NULL DEFAULT 0",
            "pending_unpair"
        );
        // 对端序号纪元(Hello.epoch):存量行 0 = 未见过,首次收到只记录
        // 不重置游标,兼容升级前已同步的进度。
        add_col!(
            "peers",
            "ALTER TABLE peers ADD COLUMN peer_epoch INTEGER NOT NULL DEFAULT 0",
            "peer_epoch"
        );
        // 富文本/阅后即焚/相册/剧透/已编辑(v2.7 预览,旧库补列)。
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN entities TEXT NOT NULL DEFAULT ''",
            "entities"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN expire_after_sec INTEGER NOT NULL DEFAULT 0",
            "expire_after_sec"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN album_id TEXT NOT NULL DEFAULT ''",
            "album_id"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN spoiler INTEGER NOT NULL DEFAULT 0",
            "spoiler"
        );
        add_col!(
            "messages",
            "ALTER TABLE messages ADD COLUMN edited INTEGER NOT NULL DEFAULT 0",
            "edited"
        );
        // ops (peer_id, pseq) 唯一:先清掉历史重复行再建唯一索引。
        conn.execute_batch(
            "DELETE FROM ops WHERE seq NOT IN (SELECT MAX(seq) FROM ops GROUP BY peer_id, pseq)",
        )
        .sql()?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_ops_peer_pseq ON ops(peer_id, pseq)",
        )
        .sql()?;
        // 墓碑过期清理(与 deleteOpTtlMs 同生命周期:超过该窗口的对端
        // 反正收不到删除通知了,迟到的重复投递不会再发生)。
        conn.execute(
            "DELETE FROM deleted_msgs WHERE at_ms < ?",
            params![now_ms() - Store::DELETE_OP_TTL_MS],
        )
        .sql()?;
        Ok(())
    })
}

fn chunks<T>(list: &[T], size: usize) -> impl Iterator<Item = &[T]> {
    list.chunks(size)
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

fn peer_from_row(r: &Row) -> rusqlite::Result<Peer> {
    Ok(Peer {
        device_id: r.get("device_id")?,
        device_name: r.get("device_name")?,
        platform: r.get("platform")?,
        cert_fingerprint: r.get("cert_fingerprint")?,
        token: r.get("token")?,
        device_model: r.get::<_, Option<String>>("device_model")?.unwrap_or_default(),
        is_self_device: r.get::<_, Option<i64>>("is_self")?.unwrap_or(0) == 1,
        last_host: r.get("last_host")?,
        last_port: r.get("last_port")?,
        paired_at_ms: r.get("paired_at_ms")?,
        last_seen_ms: r.get("last_seen_ms")?,
        my_applied_seq: r.get("my_applied_seq")?,
        peer_applied_seq: r.get("peer_applied_seq")?,
        peer_epoch: r.get::<_, Option<i64>>("peer_epoch")?.unwrap_or(0),
        cert_der_base64: r.get::<_, Option<String>>("cert_der")?.unwrap_or_default(),
    })
}

fn decode_reactions(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let Ok(Value::Object(pairs)) = json::parse(raw) else {
        return Vec::new();
    };
    pairs
        .into_iter()
        .map(|(k, v)| {
            let s = match v {
                Value::Str(s) => s,
                Value::Num(n) => n,
                Value::Bool(b) => b.to_string(),
                Value::Null => "null".to_string(),
                other => other.to_json(),
            };
            (k, s)
        })
        .collect()
}

fn encode_reactions(reactions: &[(String, String)]) -> String {
    Value::Object(
        reactions
            .iter()
            .map(|(k, v)| (k.clone(), Value::str(v.clone())))
            .collect(),
    )
    .to_json()
}

fn message_from_row(r: &Row) -> rusqlite::Result<Message> {
    Ok(Message {
        msg_id: r.get("msg_id")?,
        conv_id: r.get("conv_id")?,
        sender_id: r.get("sender_id")?,
        lamport: r.get("lamport")?,
        created_at_ms: r.get("created_at_ms")?,
        kind: r.get("kind")?,
        text: r.get("text")?,
        file_id: r.get("file_id")?,
        file_name: r.get("file_name")?,
        file_size: r.get("file_size")?,
        file_sha256: r.get("file_sha256")?,
        file_path: r.get("file_path")?,
        file_state: r.get("file_state")?,
        duration_ms: r.get::<_, Option<i64>>("duration_ms")?.unwrap_or(0),
        read: r.get::<_, Option<i64>>("read")?.unwrap_or(0) == 1,
        reactions: decode_reactions(
            r.get::<_, Option<String>>("reactions")?.as_deref(),
        ),
        send_state: r.get::<_, Option<i64>>("send_state")?.unwrap_or(0),
        entities: r.get::<_, Option<String>>("entities")?.unwrap_or_default(),
        expire_after_sec: r
            .get::<_, Option<i64>>("expire_after_sec")?
            .unwrap_or(0),
        album_id: r.get::<_, Option<String>>("album_id")?.unwrap_or_default(),
        spoiler: r.get::<_, Option<i64>>("spoiler")?.unwrap_or(0) == 1,
        edited: r.get::<_, Option<i64>>("edited")?.unwrap_or(0) == 1,
    })
}

fn query_peers(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Peer>> {
    let mut stmt = conn.prepare(sql).sql()?;
    let mapped = stmt.query_map(args, peer_from_row).sql()?;
    mapped.collect::<std::result::Result<Vec<_>, _>>().sql()
}

fn query_messages(
    conn: &Connection,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<Message>> {
    let mut stmt = conn.prepare(sql).sql()?;
    let mapped = stmt.query_map(args, message_from_row).sql()?;
    mapped.collect::<std::result::Result<Vec<_>, _>>().sql()
}

impl Store {
    // ---------------------------------------------------------------- peers

    pub fn upsert_peer(&self, p: &Peer) -> Result<()> {
        let inner = self.lock();
        let conn = &inner.conn;
        conn.execute(
            "INSERT INTO peers (device_id, device_name, platform, cert_fingerprint,
           token, device_model, is_self, last_host, last_port, paired_at_ms, last_seen_ms,
           my_applied_seq, peer_applied_seq, cert_der)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(device_id) DO UPDATE SET
           device_name=excluded.device_name,
           platform=excluded.platform,
           cert_fingerprint=excluded.cert_fingerprint,
           token=excluded.token,
           device_model=excluded.device_model,
           is_self=CASE WHEN excluded.is_self=1 THEN 1 ELSE peers.is_self END,
           paired_at_ms=excluded.paired_at_ms,
           last_host=COALESCE(excluded.last_host, peers.last_host),
           last_port=COALESCE(excluded.last_port, peers.last_port),
           cert_der=CASE WHEN excluded.cert_der='' THEN peers.cert_der ELSE excluded.cert_der END",
            params![
                p.device_id,
                p.device_name,
                p.platform,
                p.cert_fingerprint,
                p.token,
                p.device_model,
                p.is_self_device as i64,
                p.last_host,
                p.last_port,
                p.paired_at_ms,
                p.last_seen_ms,
                p.my_applied_seq,
                p.peer_applied_seq,
                p.cert_der_base64,
            ],
        )
        .sql()?;
        // 重新配对成功 = 旧解绑通知作废。否则链路一建立,session-up 补发
        // 会把旧 unpairNotice 发给刚重新配对的对方,对方当场又被解除。
        conn.execute(
            "DELETE FROM unpair_outbox WHERE device_id=?",
            params![p.device_id],
        )
        .sql()?;
        Ok(())
    }

    /// 标记/取消"我的设备"(只改标记,不动信任关系)。
    pub fn set_self_device(&self, device_id: &str, is_self: bool) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE peers SET is_self=? WHERE device_id=?",
                params![is_self as i64, device_id],
            )
            .sql()?;
        Ok(())
    }

    /// 全部"我的设备"。
    pub fn self_peers(&self) -> Result<Vec<Peer>> {
        query_peers(&self.lock().conn, "SELECT * FROM peers WHERE is_self=1", &[])
    }

    pub fn is_self_device(&self, device_id: &str) -> Result<bool> {
        let inner = self.lock();
        let v: Option<i64> = inner
            .conn
            .query_row(
                "SELECT is_self FROM peers WHERE device_id=?",
                params![device_id],
                |r| r.get(0),
            )
            .optional()
            .sql()?;
        Ok(v == Some(1))
    }

    pub fn get_peer(&self, device_id: &str) -> Result<Option<Peer>> {
        let inner = self.lock();
        inner
            .conn
            .query_row(
                "SELECT * FROM peers WHERE device_id=?",
                params![device_id],
                peer_from_row,
            )
            .optional()
            .sql()
    }

    pub fn all_peers(&self) -> Result<Vec<Peer>> {
        query_peers(&self.lock().conn, "SELECT * FROM peers", &[])
    }

    pub fn remove_peer(&self, device_id: &str) -> Result<()> {
        self.lock()
            .conn
            .execute("DELETE FROM peers WHERE device_id=?", params![device_id])
            .sql()?;
        Ok(())
    }

    pub fn update_peer_seen(
        &self,
        device_id: &str,
        host: &str,
        port: i64,
        at_ms: i64,
    ) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE peers SET last_host=?, last_port=?, last_seen_ms=? WHERE device_id=?",
                params![host, port, at_ms, device_id],
            )
            .sql()?;
        Ok(())
    }

    /// 对端资料同步里的名称更新(仅展示名,不动信任关系)。
    pub fn update_peer_name(&self, device_id: &str, name: &str) -> Result<()> {
        if name.is_empty() {
            return Ok(());
        }
        self.lock()
            .conn
            .execute(
                "UPDATE peers SET device_name=? WHERE device_id=?",
                params![name, device_id],
            )
            .sql()?;
        Ok(())
    }

    pub fn set_my_applied_seq(&self, device_id: &str, seq: i64) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE peers SET my_applied_seq=? WHERE device_id=?",
                params![seq, device_id],
            )
            .sql()?;
        Ok(())
    }

    pub fn set_peer_applied_seq(&self, device_id: &str, seq: i64) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE peers SET peer_applied_seq=? WHERE device_id=?",
                params![seq, device_id],
            )
            .sql()?;
        Ok(())
    }

    pub fn set_peer_epoch(&self, device_id: &str, epoch: i64) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE peers SET peer_epoch=? WHERE device_id=?",
                params![epoch, device_id],
            )
            .sql()?;
        Ok(())
    }

    /// 本机序号纪元:数据库首次需要时生成随机正 int64(<2^62)并持久化
    /// 到 meta 表;重装/清库后新库重新生成,对端据此识别序号空间重置。
    /// 备份恢复会连同纪元一起恢复(与游标同属一份快照,语义自洽)。
    pub fn local_epoch(&self) -> Result<i64> {
        let mut inner = self.lock();
        if let Some(e) = inner.local_epoch {
            return Ok(e);
        }
        let raw: Option<String> = inner
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key='sync_epoch'",
                [],
                |r| r.get(0),
            )
            .optional()
            .sql()?;
        let mut epoch = raw
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        if epoch <= 0 {
            let mut rnd = [0u8; 8];
            if !llcrypto::random_bytes(&mut rnd) {
                return Err(Error::Io("random source failed".into()));
            }
            // <2^62 的正数,避开符号位与 JS 安全整数边界问题(同 Dart)。
            epoch = (u64::from_le_bytes(rnd) & ((1u64 << 62) - 1)) as i64;
            if epoch == 0 {
                epoch = 1;
            }
            inner
                .conn
                .execute(
                    "INSERT OR REPLACE INTO meta (key, value) VALUES ('sync_epoch', ?)",
                    params![epoch.to_string()],
                )
                .sql()?;
        }
        inner.local_epoch = Some(epoch);
        Ok(epoch)
    }

    /// 我已发给 device_id 的最大 op seq。append_op 先自增 next_op_seq
    /// 再以其为 seq,故 next_op_seq 本身即已发最大值(从未发过 = 0)。
    pub fn max_issued_seq(&self, device_id: &str) -> Result<i64> {
        let inner = self.lock();
        let v: Option<Option<i64>> = inner
            .conn
            .query_row(
                "SELECT next_op_seq AS n FROM peers WHERE device_id=?",
                params![device_id],
                |r| r.get(0),
            )
            .optional()
            .sql()?;
        Ok(v.flatten().unwrap_or(0))
    }

    /// 把对端回报的游标钳制到 [0, 已发最大 seq]:诚实对端不可能应用
    /// 我从未发出的 seq,超大/负数游标必然来自伪造、纪元错位或损坏,
    /// 不得据此压缩 ops 或标记送达(调用方对越界值整体忽略)。
    pub fn clamp_peer_cursor(&self, device_id: &str, cursor: i64) -> Result<i64> {
        if cursor <= 0 {
            return Ok(0);
        }
        let max = self.max_issued_seq(device_id)?;
        Ok(if cursor > max { max } else { cursor })
    }

    // -------------------------------------------------------- conversations

    pub fn ensure_conversation(&self, conv_id: &str, peer_id: &str) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "INSERT OR IGNORE INTO conversations (conv_id, peer_id, created_at_ms) VALUES (?,?,?)",
                params![conv_id, peer_id, now_ms()],
            )
            .sql()?;
        Ok(())
    }

    // ------------------------------------------------------------- messages

    /// 幂等写入(INSERT OR IGNORE;墓碑优先)。返回 true 表示是新消息。
    /// 已被删除过的消息(墓碑在案)不再复活:双链路场景下,一条链路
    /// 拥塞中的迟到投递会晚于另一条链路上的删除到达,没有墓碑时
    /// INSERT OR IGNORE 会把已删除的消息重新插回来。
    pub fn insert_message(&self, m: &Message) -> Result<bool> {
        let inner = self.lock();
        let conn = &inner.conn;
        let tomb: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM deleted_msgs WHERE msg_id=? LIMIT 1",
                params![m.msg_id],
                |r| r.get(0),
            )
            .optional()
            .sql()?;
        if tomb.is_some() {
            return Ok(false);
        }
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO messages
           (msg_id, conv_id, sender_id, lamport, created_at_ms, kind, text,
            file_id, file_name, file_size, file_sha256, file_path, file_state,
            duration_ms, read, reactions, send_state, entities,
            expire_after_sec, album_id, spoiler, edited)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    m.msg_id,
                    m.conv_id,
                    m.sender_id,
                    m.lamport,
                    m.created_at_ms,
                    m.kind,
                    m.text,
                    m.file_id,
                    m.file_name,
                    m.file_size,
                    m.file_sha256,
                    m.file_path,
                    m.file_state,
                    m.duration_ms,
                    m.read as i64,
                    encode_reactions(&m.reactions),
                    m.send_state,
                    m.entities,
                    m.expire_after_sec,
                    m.album_id,
                    m.spoiler as i64,
                    m.edited as i64,
                ],
            )
            .sql()?;
        Ok(changed > 0)
    }

    pub fn get_message(&self, msg_id: &str) -> Result<Option<Message>> {
        let inner = self.lock();
        inner
            .conn
            .query_row(
                "SELECT * FROM messages WHERE msg_id=?",
                params![msg_id],
                message_from_row,
            )
            .optional()
            .sql()
    }

    /// 编辑消息正文(本地落库;同步由 sync 层发 edited 信封)。
    pub fn update_message_text(
        &self,
        msg_id: &str,
        text: &str,
        entities: &str,
    ) -> Result<bool> {
        let changed = self
            .lock()
            .conn
            .execute(
                "UPDATE messages SET text=?, entities=?, edited=1 WHERE msg_id=?",
                params![text, entities, msg_id],
            )
            .sql()?;
        Ok(changed > 0)
    }

    /// 全部文件类消息(文件中心:已收/已发文件列表,新→旧)。
    pub fn list_file_messages(&self, limit: i64) -> Result<Vec<Message>> {
        query_messages(
            &self.lock().conn,
            "SELECT * FROM messages WHERE kind IN (1,2,3,4) \
             ORDER BY created_at_ms DESC LIMIT ?",
            &[&limit],
        )
    }

    /// 某会话全部媒体(查看器滑动/群文件)。
    pub fn list_media_messages(&self, conv_id: &str, limit: i64) -> Result<Vec<Message>> {
        query_messages(
            &self.lock().conn,
            "SELECT * FROM messages WHERE conv_id=? AND kind IN (1,3) \
             ORDER BY lamport ASC, created_at_ms ASC LIMIT ?",
            &[&conv_id, &limit],
        )
    }

    /// 本地文件占用统计(文件中心存储清理)。返回 (count, bytes)。
    pub fn file_storage_stats(&self) -> Result<(i64, i64)> {
        let inner = self.lock();
        inner
            .conn
            .query_row(
                "SELECT COUNT(*) AS c, COALESCE(SUM(file_size),0) AS b \
                 FROM messages WHERE kind IN (1,2,3,4) AND file_state=3",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .sql()
    }

    /// 消息列表使用全字段稳定游标。Lamport 保证因果顺序,created_at_ms
    /// 与 msg_id 只为并发消息决胜;三个值必须一起参与分页,否则同一
    /// Lamport 的消息会在翻页时漏掉。before 为上一页最旧一条的
    /// (lamport, created_at_ms, msg_id) 三元组;before_lamport 为旧
    /// 调用方兼容路径(新 UI 必须传三元组)。结果按升序(旧→新)。
    pub fn list_messages(
        &self,
        conv_id: &str,
        limit: i64,
        before: Option<(i64, i64, &str)>,
        before_lamport: Option<i64>,
    ) -> Result<Vec<Message>> {
        const ORDER_DESC: &str = "ORDER BY lamport DESC, created_at_ms DESC, msg_id DESC";
        let inner = self.lock();
        let mut rows = if let Some((lamport, created, msg_id)) = before {
            query_messages(
                &inner.conn,
                &format!(
                    "SELECT * FROM messages WHERE conv_id=? AND \
                     (lamport<? OR (lamport=? AND \
                     (created_at_ms<? OR (created_at_ms=? AND msg_id<?)))) \
                     {ORDER_DESC} LIMIT ?"
                ),
                &[&conv_id, &lamport, &lamport, &created, &created, &msg_id, &limit],
            )?
        } else if let Some(lamport) = before_lamport {
            query_messages(
                &inner.conn,
                &format!(
                    "SELECT * FROM messages WHERE conv_id=? AND lamport<? \
                     {ORDER_DESC} LIMIT ?"
                ),
                &[&conv_id, &lamport, &limit],
            )?
        } else {
            query_messages(
                &inner.conn,
                &format!("SELECT * FROM messages WHERE conv_id=? {ORDER_DESC} LIMIT ?"),
                &[&conv_id, &limit],
            )?
        };
        rows.reverse();
        Ok(rows)
    }

    pub fn delete_messages(&self, conv_id: &str, msg_ids: &[String]) -> Result<()> {
        if msg_ids.is_empty() {
            return Ok(());
        }
        let now = now_ms();
        let inner = self.lock();
        for batch in chunks(msg_ids, 500) {
            let marks = marks(batch.len());
            tx(&inner.conn, |conn| {
                // 墓碑作用域:只给"在本会话内"或"本地尚不存在"的消息写墓碑
                // (后者防删除先于消息到达时迟到投递复活)。已存在于其他会话
                // 的 msg_id 不写墓碑——否则任一已配对对端可在自己会话里发一条
                // 删除,跨会话抑制/封杀不属于它的消息。
                let elsewhere: HashSet<String> = {
                    let mut stmt = conn
                        .prepare(&format!(
                            "SELECT msg_id FROM messages WHERE conv_id<>? AND msg_id IN ({marks})"
                        ))
                        .sql()?;
                    let args: Vec<&dyn rusqlite::ToSql> = std::iter::once(&conv_id as &dyn rusqlite::ToSql)
                        .chain(batch.iter().map(|s| s as &dyn rusqlite::ToSql))
                        .collect();
                    let mapped = stmt
                        .query_map(params_from_iter(args), |r| r.get::<_, String>(0))
                        .sql()?;
                    mapped
                        .collect::<std::result::Result<HashSet<_>, _>>()
                        .sql()?
                };
                let args: Vec<&dyn rusqlite::ToSql> =
                    std::iter::once(&conv_id as &dyn rusqlite::ToSql)
                        .chain(batch.iter().map(|s| s as &dyn rusqlite::ToSql))
                        .collect();
                conn.execute(
                    &format!(
                        "DELETE FROM messages WHERE conv_id=? AND msg_id IN ({marks})"
                    ),
                    params_from_iter(args),
                )
                .sql()?;
                let mut stmt = conn
                    .prepare(
                        "INSERT OR REPLACE INTO deleted_msgs (msg_id, at_ms) VALUES (?,?)",
                    )
                    .sql()?;
                for id in batch {
                    if elsewhere.contains(id) {
                        continue;
                    }
                    stmt.execute(params![id, now]).sql()?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// 清空会话消息。remove_conversation 同时删除会话行(解绑/删会话场景);
    /// 默认保留会话行(普通"清空消息"场景),避免孤儿/墓碑误删。
    /// 全部消息进墓碑表,防迟到重投复活。
    pub fn clear_conversation(
        &self,
        conv_id: &str,
        remove_conversation: bool,
    ) -> Result<()> {
        let now = now_ms();
        let inner = self.lock();
        tx(&inner.conn, |conn| {
            let ids: Vec<String> = {
                let mut stmt = conn
                    .prepare("SELECT msg_id FROM messages WHERE conv_id=?")
                    .sql()?;
                let mapped = stmt
                    .query_map(params![conv_id], |r| r.get::<_, String>(0))
                    .sql()?;
                mapped
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .sql()?
            };
            conn.execute("DELETE FROM messages WHERE conv_id=?", params![conv_id])
                .sql()?;
            let mut stmt = conn
                .prepare("INSERT OR REPLACE INTO deleted_msgs (msg_id, at_ms) VALUES (?,?)")
                .sql()?;
            for id in &ids {
                stmt.execute(params![id, now]).sql()?;
            }
            drop(stmt);
            if remove_conversation {
                conn.execute(
                    "DELETE FROM conversations WHERE conv_id=?",
                    params![conv_id],
                )
                .sql()?;
            }
            Ok(())
        })
    }

    /// 彻底删除会话并返回被删消息,供上层安全清理其收件附件。
    /// purge_tombstones 仅用于解除配对:该会话的重投防护也随本地数据归零。
    pub fn delete_conversation(
        &self,
        conv_id: &str,
        purge_tombstones: bool,
    ) -> Result<Vec<Message>> {
        let inner = self.lock();
        let removed = query_messages(
            &inner.conn,
            "SELECT * FROM messages WHERE conv_id=?",
            &[&conv_id],
        )?;
        tx(&inner.conn, |conn| {
            conn.execute("DELETE FROM messages WHERE conv_id=?", params![conv_id])
                .sql()?;
            conn.execute(
                "DELETE FROM conversations WHERE conv_id=?",
                params![conv_id],
            )
            .sql()?;
            conn.execute(
                "DELETE FROM lamport_watermarks WHERE conv_id=?",
                params![conv_id],
            )
            .sql()?;
            if purge_tombstones && !removed.is_empty() {
                let mut stmt = conn
                    .prepare("DELETE FROM deleted_msgs WHERE msg_id=?")
                    .sql()?;
                for m in &removed {
                    stmt.execute(params![m.msg_id]).sql()?;
                }
            }
            Ok(())
        })?;
        Ok(removed)
    }

    /// 清除会话内的解绑墓碑系统消息:重新配对成功时调用——旧墓碑
    /// "已与 X 解除配对…"残留会在新会话顶部冒出,误导用户。
    pub fn purge_tombstones(&self, conv_id: &str) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "DELETE FROM messages WHERE conv_id=? AND kind=?",
                params![conv_id, Message::KIND_SYSTEM],
            )
            .sql()?;
        Ok(())
    }

    pub fn update_file_state(
        &self,
        msg_id: &str,
        state: i64,
        file_path: Option<&str>,
    ) -> Result<()> {
        let inner = self.lock();
        match file_path {
            Some(path) => inner.conn.execute(
                "UPDATE messages SET file_state=?, file_path=? WHERE msg_id=?",
                params![state, path, msg_id],
            ),
            None => inner.conn.execute(
                "UPDATE messages SET file_state=? WHERE msg_id=?",
                params![state, msg_id],
            ),
        }
        .sql()?;
        Ok(())
    }

    /// 按文件接收状态取消息(启动恢复:进程被杀时残留的 transferring)。
    pub fn messages_with_file_state(&self, state: i64) -> Result<Vec<Message>> {
        query_messages(
            &self.lock().conn,
            "SELECT * FROM messages WHERE file_state=? \
             AND file_id IS NOT NULL AND file_id<>'' ORDER BY created_at_ms ASC",
            &[&state],
        )
    }

    pub fn set_send_state(&self, msg_id: &str, state: i64) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE messages SET send_state=? WHERE msg_id=?",
                params![state, msg_id],
            )
            .sql()?;
        Ok(())
    }

    /// 会话内下一条消息的 Lamport 时钟值。
    ///
    /// 分配值 = max(持久水位, 库内 MAX(lamport)+1):
    ///  - 水位(≥ 已分配值)防"删除最高位消息后取 MAX 回退复用旧号";
    ///  - 取 MAX+1 兜住【对端/镜像消息带来的更高号】——双方各自独立
    ///    分配 lamport,若只看本机水位,本地新消息会拿到旧号,
    ///    排序时插进历史中间(发送顺序错乱的根因)。
    pub fn next_lamport(&self, conv_id: &str) -> Result<i64> {
        let inner = self.lock();
        tx(&inner.conn, |conn| {
            let m: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(lamport), 0) AS m FROM messages WHERE conv_id=?",
                    params![conv_id],
                    |r| r.get(0),
                )
                .sql()?;
            let mut next = m + 1;
            let w: Option<i64> = conn
                .query_row(
                    "SELECT next FROM lamport_watermarks WHERE conv_id=?",
                    params![conv_id],
                    |r| r.get(0),
                )
                .optional()
                .sql()?;
            if let Some(w) = w {
                if w > next {
                    next = w;
                }
                conn.execute(
                    "UPDATE lamport_watermarks SET next=? WHERE conv_id=?",
                    params![next + 1, conv_id],
                )
                .sql()?;
            } else {
                conn.execute(
                    "INSERT INTO lamport_watermarks (conv_id, next) VALUES (?,?)",
                    params![conv_id, next + 1],
                )
                .sql()?;
            }
            Ok(next)
        })
    }

    /// 接收消息时推进持久 Lamport 水位。不能只靠 MAX(messages.lamport):
    /// 高位消息之后若被删除/会话被清空,下一条本机消息会拿到旧号并插进
    /// 历史中间;重启后这种偏差尤其明显。
    pub fn observe_lamport(&self, conv_id: &str, received_lamport: i64) -> Result<()> {
        if received_lamport < 0 {
            return Ok(());
        }
        let inner = self.lock();
        tx(&inner.conn, |conn| {
            let w: Option<i64> = conn
                .query_row(
                    "SELECT next FROM lamport_watermarks WHERE conv_id=?",
                    params![conv_id],
                    |r| r.get(0),
                )
                .optional()
                .sql()?;
            let next = received_lamport + 1;
            match w {
                None => {
                    conn.execute(
                        "INSERT INTO lamport_watermarks (conv_id, next) VALUES (?,?)",
                        params![conv_id, next],
                    )
                    .sql()?;
                }
                Some(w) if w < next => {
                    conn.execute(
                        "UPDATE lamport_watermarks SET next=? WHERE conv_id=?",
                        params![next, conv_id],
                    )
                    .sql()?;
                }
                _ => {}
            }
            Ok(())
        })
    }
}

impl Store {
    // -------------------------------------------------- 回执 / 回应 / 搜索

    /// 会话内未回执的入向消息 ID(发送已读回执的依据)。
    pub fn unread_incoming(
        &self,
        conv_id: &str,
        my_device_id: &str,
    ) -> Result<Vec<String>> {
        let inner = self.lock();
        let mut stmt = inner
            .conn
            .prepare(
                "SELECT msg_id FROM messages WHERE conv_id=? AND sender_id<>? AND read=0",
            )
            .sql()?;
        let mapped = stmt
            .query_map(params![conv_id, my_device_id], |r| {
                r.get::<_, String>(0)
            })
            .sql()?;
        mapped.collect::<std::result::Result<Vec<_>, _>>().sql()
    }

    /// 置已读标记(仅命中 authors 里的设备发的消息;镜像副本按原作者命中)。
    pub fn mark_read(&self, msg_ids: &[String], authors: &[String]) -> Result<i64> {
        if msg_ids.is_empty() || authors.is_empty() {
            return Ok(0);
        }
        let inner = self.lock();
        let mut updated = 0i64;
        for id_batch in chunks(msg_ids, 500) {
            for author_batch in chunks(authors, 500) {
                let sql = format!(
                    "UPDATE messages SET read=1 WHERE msg_id IN ({}) AND sender_id IN ({})",
                    marks(id_batch.len()),
                    marks(author_batch.len())
                );
                let args: Vec<&dyn rusqlite::ToSql> = id_batch
                    .iter()
                    .chain(author_batch.iter())
                    .map(|s| s as &dyn rusqlite::ToSql)
                    .collect();
                updated += inner
                    .conn
                    .execute(&sql, params_from_iter(args))
                    .sql()? as i64;
            }
        }
        Ok(updated)
    }

    /// 按 msg_id 无条件置已读(本地"我已读"语义:入向消息,防重复回执)。
    pub fn mark_read_by_ids(&self, msg_ids: &[String]) -> Result<i64> {
        if msg_ids.is_empty() {
            return Ok(0);
        }
        let inner = self.lock();
        let mut updated = 0i64;
        for batch in chunks(msg_ids, 500) {
            let sql = format!(
                "UPDATE messages SET read=1 WHERE msg_id IN ({})",
                marks(batch.len())
            );
            let args: Vec<&dyn rusqlite::ToSql> =
                batch.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            updated += inner
                .conn
                .execute(&sql, params_from_iter(args))
                .sql()? as i64;
        }
        Ok(updated)
    }

    /// 增量更新表情回复(JSON 合并,单设备单 emoji)。
    pub fn update_reaction(
        &self,
        msg_id: &str,
        device_id: &str,
        emoji: &str,
    ) -> Result<()> {
        let inner = self.lock();
        let raw: Option<Option<String>> = inner
            .conn
            .query_row(
                "SELECT reactions FROM messages WHERE msg_id=?",
                params![msg_id],
                |r| r.get(0),
            )
            .optional()
            .sql()?;
        let Some(raw) = raw else {
            return Ok(());
        };
        let mut map = decode_reactions(raw.as_deref());
        if emoji.is_empty() {
            map.retain(|(k, _)| k != device_id);
        } else {
            if map.iter().any(|(k, v)| k == device_id && v == emoji) {
                return Ok(()); // 幂等
            }
            match map.iter_mut().find(|(k, _)| k == device_id) {
                Some(slot) => slot.1 = emoji.to_string(),
                None => map.push((device_id.to_string(), emoji.to_string())),
            }
        }
        inner
            .conn
            .execute(
                "UPDATE messages SET reactions=? WHERE msg_id=?",
                params![encode_reactions(&map), msg_id],
            )
            .sql()?;
        Ok(())
    }

    /// 全库消息搜索(文本 + 文件名 LIKE,已转义)。
    pub fn search_messages(&self, query: &str, limit: i64) -> Result<Vec<Message>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let esc = q
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let like = format!("%{esc}%");
        query_messages(
            &self.lock().conn,
            "SELECT * FROM messages \
             WHERE text LIKE ? ESCAPE '\\' OR file_name LIKE ? ESCAPE '\\' \
             ORDER BY created_at_ms DESC LIMIT ?",
            &[&like, &like, &limit],
        )
    }

    /// 按 fileId 反查(传输层用于重启后找回发送源文件)。
    pub fn find_message_by_file_id(
        &self,
        file_id: &str,
        sender_id: Option<&str>,
    ) -> Result<Option<Message>> {
        let inner = self.lock();
        match sender_id {
            None => inner.conn.query_row(
                "SELECT * FROM messages WHERE file_id=? LIMIT 1",
                params![file_id],
                message_from_row,
            ),
            Some(sender) => inner.conn.query_row(
                "SELECT * FROM messages WHERE file_id=? AND sender_id=? LIMIT 1",
                params![file_id, sender],
                message_from_row,
            ),
        }
        .optional()
        .sql()
    }

    /// 会话摘要(桌面/最近会话列表):每会话最后一条 + 未读数。
    /// 用 GROUP BY + MAX(lamport)(SQLite 的 max 裸列语义:取 max 所在行),
    /// lamport 并列时也只返回每会话一行,不会出现重复条目。
    pub fn conversation_summaries(
        &self,
        my_device_id: &str,
    ) -> Result<Vec<ConvSummary>> {
        let inner = self.lock();
        let mut unread: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = inner
                .conn
                .prepare(
                    "SELECT conv_id, COUNT(*) AS c FROM messages \
                     WHERE sender_id<>? AND read=0 GROUP BY conv_id",
                )
                .sql()?;
            let mapped = stmt
                .query_map(params![my_device_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .sql()?;
            for row in mapped {
                let (conv, c) = row.sql()?;
                unread.insert(conv, c);
            }
        }
        let mut stmt = inner
            .conn
            .prepare(
                "SELECT m.conv_id, m.kind, m.text, m.file_name, m.created_at_ms, m.sender_id,
             MAX(m.lamport)
      FROM messages m GROUP BY m.conv_id",
            )
            .sql()?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(ConvSummary {
                    conv_id: r.get(0)?,
                    kind: r.get(1)?,
                    text: r.get(2)?,
                    file_name: r.get(3)?,
                    at_ms: r.get(4)?,
                    sender_id: r.get(5)?,
                    unread: 0,
                })
            })
            .sql()?;
        let mut out: Vec<ConvSummary> = mapped
            .collect::<std::result::Result<Vec<_>, _>>()
            .sql()?;
        for s in &mut out {
            s.unread = unread.get(&s.conv_id).copied().unwrap_or(0);
        }
        out.sort_by(|a, b| b.at_ms.cmp(&a.at_ms));
        Ok(out)
    }

    // ------------------------------------------------------------------ ops

    /// 删除类 op 的补发 TTL:2 天(与墓碑 GC 同生命周期)。
    pub const DELETE_OP_TTL_MS: i64 = 48 * 3600 * 1000;

    /// 追加 op,返回分配的【per-peer 单调】seq。调用方需在同一逻辑单元内
    /// 先写业务表。序号来自 peers.next_op_seq(持久自增),与 ops 行是否
    /// 已被压缩无关。
    ///
    /// 三条语句包在同一事务内:崩溃不会"烧掉"序号留下永久空洞
    /// (空洞会让对端连续游标卡死)。peer 行不存在时报错并回滚——调用方
    /// 必须保证目标仍在 peers 表(群扇出前过滤已解配成员)。
    pub fn append_op(
        &self,
        peer_id: &str,
        op_type: &str,
        payload: &[u8],
    ) -> Result<i64> {
        let inner = self.lock();
        tx(&inner.conn, |conn| {
            conn.execute(
                "UPDATE peers SET next_op_seq = next_op_seq + 1 WHERE device_id=?",
                params![peer_id],
            )
            .sql()?;
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT next_op_seq AS n FROM peers WHERE device_id=?",
                    params![peer_id],
                    |r| r.get(0),
                )
                .optional()
                .sql()?;
            let Some(seq) = seq else {
                return Err(Error::Store(format!(
                    "appendOp: peer {peer_id} not in peers table"
                )));
            };
            conn.execute(
                "INSERT INTO ops (peer_id, pseq, type, payload, created_ms) VALUES (?,?,?,?,?)",
                params![peer_id, seq, op_type, payload, now_ms()],
            )
            .sql()?;
            Ok(seq)
        })
    }

    /// 对端游标之后的全部 op(重连补发)。删除类 op 超过 DELETE_OP_TTL_MS
    /// 未送达时以 **noop 占位**返回:接收方游标按前缀连续推进,直接跳过
    /// 会把这个序号变成永久空洞,ACK 卡死 + 每次重连全量重放。
    pub fn ops_since(&self, peer_id: &str, seq: i64) -> Result<Vec<Op>> {
        let now = now_ms();
        let inner = self.lock();
        let mut stmt = inner
            .conn
            .prepare(
                "SELECT * FROM ops WHERE peer_id=? AND pseq>? ORDER BY pseq ASC",
            )
            .sql()?;
        let mapped = stmt
            .query_map(params![peer_id, seq], |r| {
                Ok((
                    r.get::<_, i64>("pseq")?,
                    r.get::<_, String>("peer_id")?,
                    r.get::<_, String>("type")?,
                    r.get::<_, Vec<u8>>("payload")?,
                    r.get::<_, Option<i64>>("created_ms")?.unwrap_or(0),
                ))
            })
            .sql()?;
        let mut out = Vec::new();
        for row in mapped {
            let (pseq, pid, op_type, payload, created) = row.sql()?;
            if (op_type == Op::TYPE_DELETE || op_type == Op::TYPE_CLEAR)
                && created > 0
                && now - created > Self::DELETE_OP_TTL_MS
            {
                // 过期墓碑:不再补发内容,但保留序号占位推进对端游标。
                out.push(Op {
                    seq: pseq,
                    peer_id: peer_id.to_string(),
                    op_type: Op::TYPE_NOOP.to_string(),
                    payload: Vec::new(),
                });
                continue;
            }
            out.push(Op {
                seq: pseq,
                peer_id: pid,
                op_type,
                payload,
            });
        }
        Ok(out)
    }

    /// 对端已 ACK 的 op 压缩清理。游标先钳制到已发最大值:
    /// 超大游标(伪造/纪元错位)不得把未确认的 op 一并删掉;
    /// 解绑清理传 1<<62 仍可删光已发 op(钳制后 = 全部)。
    pub fn compact_ops(&self, peer_id: &str, acked_seq: i64) -> Result<()> {
        let clamped = self.clamp_peer_cursor(peer_id, acked_seq)?;
        if clamped <= 0 {
            return Ok(());
        }
        self.lock()
            .conn
            .execute(
                "DELETE FROM ops WHERE peer_id=? AND pseq<=?",
                params![peer_id, clamped],
            )
            .sql()?;
        Ok(())
    }

    // --------------------------------------------------------------- groups

    pub fn insert_group(&self, g: &Group) -> Result<()> {
        // 三步写在同一事务:崩溃窗口"群存在但成员为空"会让群消息静默不扇出。
        let inner = self.lock();
        tx(&inner.conn, |conn| {
            conn.execute(
                "INSERT OR REPLACE INTO groups (group_id, name, created_at_ms) VALUES (?,?,?)",
                params![g.id, g.name, g.created_at_ms],
            )
            .sql()?;
            conn.execute(
                "DELETE FROM group_members WHERE group_id=?",
                params![g.id],
            )
            .sql()?;
            let mut stmt = conn
                .prepare(
                    "INSERT OR IGNORE INTO group_members (group_id, device_id) VALUES (?,?)",
                )
                .sql()?;
            for m in &g.member_ids {
                stmt.execute(params![g.id, m]).sql()?;
            }
            Ok(())
        })
    }

    fn group_members(conn: &Connection, group_id: &str) -> Result<Vec<String>> {
        let mut stmt = conn
            .prepare("SELECT device_id FROM group_members WHERE group_id=?")
            .sql()?;
        let mapped = stmt
            .query_map(params![group_id], |r| r.get::<_, String>(0))
            .sql()?;
        mapped.collect::<std::result::Result<Vec<_>, _>>().sql()
    }

    pub fn all_groups(&self) -> Result<Vec<Group>> {
        let inner = self.lock();
        let rows: Vec<(String, String, i64)> = {
            let mut stmt = inner
                .conn
                .prepare("SELECT * FROM groups ORDER BY created_at_ms DESC")
                .sql()?;
            let mapped = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>("group_id")?,
                        r.get::<_, String>("name")?,
                        r.get::<_, i64>("created_at_ms")?,
                    ))
                })
                .sql()?;
            mapped
                .collect::<std::result::Result<Vec<_>, _>>()
                .sql()?
        };
        let mut out = Vec::new();
        for (id, name, created_at_ms) in rows {
            let member_ids = Self::group_members(&inner.conn, &id)?;
            out.push(Group {
                id,
                name,
                created_at_ms,
                member_ids,
            });
        }
        Ok(out)
    }

    pub fn get_group(&self, group_id: &str) -> Result<Option<Group>> {
        let inner = self.lock();
        let row: Option<(String, i64)> = inner
            .conn
            .query_row(
                "SELECT * FROM groups WHERE group_id=?",
                params![group_id],
                |r| {
                    Ok((
                        r.get::<_, String>("name")?,
                        r.get::<_, i64>("created_at_ms")?,
                    ))
                },
            )
            .optional()
            .sql()?;
        let Some((name, created_at_ms)) = row else {
            return Ok(None);
        };
        let member_ids = Self::group_members(&inner.conn, group_id)?;
        Ok(Some(Group {
            id: group_id.to_string(),
            name,
            created_at_ms,
            member_ids,
        }))
    }

    /// 删除群定义 + 群成员表 + 群会话与消息(被移出/解散/自解散)。
    /// keep_messages 退群自删时保留历史。
    ///
    /// ⚠ 不再按 peer_id 删除 ops:ops 表按成员 deviceId 入账、不区分 1:1 与群,
    /// 按成员删会把发给该成员的所有未 ACK 1:1 消息一并摧毁(且把刚广播的
    /// 解散 op 自己删掉,离线成员永远收不到解散通知)。群 op 留待对端 ACK
    /// 后自然压缩;接收端收到解散通知时自行清理本地群数据。
    pub fn delete_group(&self, group_id: &str, keep_messages: bool) -> Result<()> {
        let conv_id = Group::conv_id_of(group_id);
        let inner = self.lock();
        tx(&inner.conn, |conn| {
            conn.execute(
                "DELETE FROM groups WHERE group_id=?",
                params![group_id],
            )
            .sql()?;
            conn.execute(
                "DELETE FROM group_members WHERE group_id=?",
                params![group_id],
            )
            .sql()?;
            if !keep_messages {
                conn.execute(
                    "DELETE FROM messages WHERE conv_id=?",
                    params![conv_id],
                )
                .sql()?;
                conn.execute(
                    "DELETE FROM conversations WHERE conv_id=?",
                    params![conv_id],
                )
                .sql()?;
            }
            Ok(())
        })
    }

    /// 群成员(不含本机;且必须仍是已配对 peer——解配的成员留在群定义里
    /// 只是历史信息,向其扇出会在 append_op 处报错)。
    pub fn group_recipients(&self, group_id: &str) -> Result<Vec<String>> {
        let Some(g) = self.get_group(group_id)? else {
            return Ok(Vec::new());
        };
        let self_id = self.lock().self_id.clone();
        let mut out = Vec::new();
        for id in g.member_ids {
            if id != self_id && self.get_peer(&id)?.is_some() {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// 从所有群定义里移除某设备(解绑时调用,防止后续扇出命中已删 peer)。
    pub fn remove_from_all_groups(&self, device_id: &str) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "DELETE FROM group_members WHERE device_id=?",
                params![device_id],
            )
            .sql()?;
        Ok(())
    }

    // -------------------------------------------------------- unpair outbox

    /// 排一条"待送达的解绑通知"(对端离线时入箱,链路恢复时补发)。
    pub fn queue_unpair_notice(&self, peer: &Peer) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "INSERT OR REPLACE INTO unpair_outbox \
                 (device_id, cert_fingerprint, token, created_ms, host, port) \
                 VALUES (?,?,?,?,?,?)",
                params![
                    peer.device_id,
                    peer.cert_fingerprint,
                    peer.token,
                    now_ms(),
                    peer.last_host,
                    peer.last_port,
                ],
            )
            .sql()?;
        Ok(())
    }

    pub fn unpair_outbox(&self) -> Result<Vec<Peer>> {
        let inner = self.lock();
        let mut stmt = inner
            .conn
            .prepare("SELECT * FROM unpair_outbox ORDER BY created_ms ASC")
            .sql()?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(Peer {
                    device_id: r.get("device_id")?,
                    cert_fingerprint: r.get("cert_fingerprint")?,
                    token: r.get("token")?,
                    paired_at_ms: r.get("created_ms")?,
                    last_host: r.get("host")?,
                    last_port: r.get("port")?,
                    ..Peer::default()
                })
            })
            .sql()?;
        mapped.collect::<std::result::Result<Vec<_>, _>>().sql()
    }

    pub fn clear_unpair_notice(&self, device_id: &str) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "DELETE FROM unpair_outbox WHERE device_id=?",
                params![device_id],
            )
            .sql()?;
        Ok(())
    }

    /// 发现层刷新地址后,同步解绑出箱里的地址(否则对端换 IP 后永远补发失败)。
    pub fn update_unpair_host(
        &self,
        device_id: &str,
        host: &str,
        port: i64,
    ) -> Result<()> {
        self.lock()
            .conn
            .execute(
                "UPDATE unpair_outbox SET host=?, port=? WHERE device_id=?",
                params![host, port, device_id],
            )
            .sql()?;
        Ok(())
    }
}
