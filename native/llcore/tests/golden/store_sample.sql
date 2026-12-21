BEGIN TRANSACTION;
CREATE TABLE conversations (
        conv_id TEXT PRIMARY KEY,
        peer_id TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
INSERT INTO "conversations" VALUES('dev-aaa:dev-self','dev-aaa',1797843994836);
CREATE TABLE deleted_msgs (
        msg_id TEXT PRIMARY KEY,
        at_ms INTEGER NOT NULL
      );
INSERT INTO "deleted_msgs" VALUES('m-del',1797843994886);
INSERT INTO "deleted_msgs" VALUES('m-ancient',1);
CREATE TABLE group_members (
        group_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        PRIMARY KEY (group_id, device_id)
      );
INSERT INTO "group_members" VALUES('grp1','dev-self');
INSERT INTO "group_members" VALUES('grp1','dev-aaa');
INSERT INTO "group_members" VALUES('grp1','dev-bbb');
CREATE TABLE groups (
        group_id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
INSERT INTO "groups" VALUES('grp1','家庭群',1700000005000);
CREATE TABLE lamport_watermarks (
        conv_id TEXT PRIMARY KEY,
        next INTEGER NOT NULL
      );
INSERT INTO "lamport_watermarks" VALUES('dev-aaa:dev-self',22);
CREATE TABLE messages (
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
      , duration_ms INTEGER NOT NULL DEFAULT 0, read INTEGER NOT NULL DEFAULT 0, reactions TEXT NOT NULL DEFAULT '{}', send_state INTEGER NOT NULL DEFAULT 0, entities TEXT NOT NULL DEFAULT '', expire_after_sec INTEGER NOT NULL DEFAULT 0, album_id TEXT NOT NULL DEFAULT '', spoiler INTEGER NOT NULL DEFAULT 0, edited INTEGER NOT NULL DEFAULT 0);
INSERT INTO "messages" VALUES('m1','dev-aaa:dev-self','dev-aaa',1,1700000010000,0,'你好,这是第一条',NULL,NULL,NULL,NULL,NULL,0,0,0,'{"dev-self":"👍"}',0,'',0,'',0,0);
INSERT INTO "messages" VALUES('m2','dev-aaa:dev-self','dev-self',2,1700000020000,0,'100%_done \ path',NULL,NULL,NULL,NULL,NULL,0,0,1,'{}',0,'[{"type":"bold","offset":0,"length":3}]',0,'',0,0);
INSERT INTO "messages" VALUES('m3','dev-aaa:dev-self','dev-aaa',3,1700000030000,1,'','file-1','photo_100%.jpg',123456,'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd','/data/files/photo.jpg',3,0,0,'{}',0,'',0,'album-1',1,0);
INSERT INTO "messages" VALUES('m4','dev-aaa:dev-self','dev-self',4,1700000040000,4,'','file-2','voice.m4a',4321,NULL,NULL,3,3200,0,'{}',3,'',60,'',0,1);
INSERT INTO "messages" VALUES('m5','g:grp1','dev-bbb',1,1700000050000,0,'群里一条',NULL,NULL,NULL,NULL,NULL,0,0,0,'{}',0,'',0,'',0,0);
INSERT INTO "messages" VALUES('m6','dev-aaa:dev-self','dev-self',5,1700000060000,5,'已与 dev-aaa 解除配对',NULL,NULL,NULL,NULL,NULL,0,0,0,'{}',0,'',0,'',0,0);
CREATE TABLE meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      );
INSERT INTO "meta" VALUES('sync_epoch','3243322147346034180');
CREATE TABLE ops (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        peer_id TEXT NOT NULL,
        type TEXT NOT NULL,
        payload BLOB NOT NULL
      , created_ms INTEGER NOT NULL DEFAULT 0, pseq INTEGER NOT NULL DEFAULT 0);
INSERT INTO "ops" VALUES(1,'dev-aaa','msg',X'010203',1797843994886,1);
INSERT INTO "ops" VALUES(2,'dev-aaa','delete',X'09',1797667594886,2);
INSERT INTO "ops" VALUES(3,'dev-bbb','msg',X'0405',1797843994886,1);
INSERT INTO "ops" VALUES(4,'dev-aaa','clear',X'0707',1797843994886,3);
CREATE TABLE peers (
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
      , next_op_seq INTEGER NOT NULL DEFAULT 0, cert_der TEXT NOT NULL DEFAULT '', pending_unpair INTEGER NOT NULL DEFAULT 0, peer_epoch INTEGER NOT NULL DEFAULT 0);
INSERT INTO "peers" VALUES('dev-aaa','Alice 手机','android','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','token-a','Xiaomi 13',0,'192.168.1.10',50051,1700000001000,1700000002000,3,2,3,'Q0VSVA==',0,424242);
INSERT INTO "peers" VALUES('dev-bbb','我的电脑','windows','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','token-b','',1,NULL,NULL,1700000003000,NULL,0,0,1,'',0,0);
CREATE TABLE unpair_outbox (
        device_id TEXT PRIMARY KEY,
        cert_fingerprint TEXT NOT NULL,
        token TEXT NOT NULL,
        created_ms INTEGER NOT NULL,
        host TEXT,
        port INTEGER
      );
INSERT INTO "unpair_outbox" VALUES('dev-ghost','cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc','token-ghost',1700000004000,'192.168.1.99',50052);
CREATE INDEX idx_messages_conv
        ON messages(conv_id, lamport, msg_id);
CREATE INDEX idx_messages_file
        ON messages(file_id);
CREATE INDEX idx_ops_peer ON ops(peer_id, seq);
CREATE UNIQUE INDEX idx_ops_peer_pseq ON ops(peer_id, pseq);
DELETE FROM "sqlite_sequence";
INSERT INTO "sqlite_sequence" VALUES('ops',4);
COMMIT;
