#!/usr/bin/env python3
"""给 Qt 桌面壳造真数据种子(开发验证用)。

经 llcore C ABI 在指定 data-dir 里建身份、已配对设备、群聊与消息
(含文件消息/未读/排队/失败状态),再用 sync.sendText 真发一条验证
落库+排队。只对临时目录使用,勿指向真实数据目录。

用法:
  python3 seed_test_data.py --data-dir /tmp/ll-qt-seed \
      [--lib native/target/debug/libllcore.so]
然后:
  QT_QPA_PLATFORM=offscreen ./native/qt/build/littlelaw-qt \
      --data-dir /tmp/ll-qt-seed --screenshot /tmp/ll-qt-shots
"""
import argparse
import ctypes
import hashlib
import json
import os
import sys
import time
import uuid


class Engine:
    def __init__(self, lib_path, data_dir):
        self.lib = ctypes.CDLL(lib_path)
        self.lib.llcore_engine_create.restype = ctypes.c_int
        self.lib.llcore_engine_call.restype = ctypes.c_int
        config = json.dumps({
            "dataDir": data_dir,
            "deviceName": "这台电脑",
            "deviceModel": "Seed Desktop",
            "platform": "linux-qt",
            "grpcPort": 0,
        }).encode()
        handle = ctypes.c_void_p()
        rc = self.lib.llcore_engine_create(
            config, len(config), ctypes.byref(handle))
        if rc != 0:
            raise SystemExit(f"engine_create failed rc={rc}")
        self.handle = handle

    def call(self, method, **fields):
        req = json.dumps({"method": method, **fields}).encode()
        cap = 1 << 20
        while True:
            out = ctypes.create_string_buffer(cap)
            out_len = ctypes.c_size_t(0)
            rc = self.lib.llcore_engine_call(
                self.handle, req, len(req), out, cap, ctypes.byref(out_len))
            if rc == -6:  # LLCORE_ERR_BUFFER,探长重试(同请求回放缓存)
                cap = out_len.value
                continue
            if rc != 0:
                raise SystemExit(f"{method} failed rc={rc}")
            return json.loads(out.raw[: out_len.value].decode())

    def close(self):
        self.lib.llcore_engine_close(self.handle)


def fp(seed):
    return hashlib.sha256(seed.encode()).hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data-dir", required=True)
    ap.add_argument("--lib", default=os.path.join(
        os.path.dirname(__file__), "..", "..", "target", "debug",
        "libllcore.so"))
    args = ap.parse_args()
    os.makedirs(args.data_dir, exist_ok=True)
    eng = Engine(os.path.abspath(args.lib), os.path.abspath(args.data_dir))
    info = eng.call("engine.info")
    me = info["deviceId"]
    now = int(time.time() * 1000)
    min_ms, hour_ms, day_ms = 60_000, 3_600_000, 86_400_000

    peers = [
        # deviceId, name, platform, model, isSelf, host, lastSeen
        ("seed-peer-linche", "林澈的手机", "Android", "Pixel 9", False,
         "192.168.1.23", now - 5 * min_ms),
        ("seed-peer-iphone", "我的 iPhone", "iOS", "iPhone 18 Pro Max", True,
         "192.168.1.24", now - 2 * min_ms),
        ("seed-peer-suxiaoman", "苏小满", "Android", "Galaxy S24", False,
         "192.168.1.31", now - day_ms - 2 * hour_ms),
    ]
    for pid, name, platform, model, is_self, host, seen in peers:
        eng.call("store.upsertPeer", peer={
            "deviceId": pid, "deviceName": name, "platform": platform,
            "certFingerprint": fp(pid), "token": f"seed-token-{pid}",
            "deviceModel": model, "isSelfDevice": is_self,
            "lastHost": host, "lastPort": 43117,
            "pairedAtMs": now - 30 * day_ms, "lastSeenMs": seen,
            "myAppliedSeq": 0, "peerAppliedSeq": 0, "peerEpoch": 0,
            "certDerBase64": "",
        })

    group_id = "seed-group-home"
    eng.call("store.insertGroup", group={
        "id": group_id, "name": "家里三台", "createdAtMs": now - 20 * day_ms,
        "memberIds": [me, "seed-peer-iphone", "seed-peer-linche"],
    })

    def conv_for(peer):
        return ":".join(sorted([me, peer]))

    lamports = {}

    def msg(conv, sender, text, at, kind=0, read=True, send_state=0,
            file_name=None, file_size=None, file_state=0, file_path=None):
        lamports[conv] = lamports.get(conv, 0) + 1
        eng.call("store.insertMessage", message={
            "msgId": str(uuid.uuid4()), "convId": conv, "senderId": sender,
            "lamport": lamports[conv], "createdAtMs": at, "kind": kind,
            "text": text, "fileId": str(uuid.uuid4()) if kind else None,
            "fileName": file_name, "fileSize": file_size,
            "fileSha256": None, "filePath": file_path,
            "fileState": file_state, "durationMs": 0, "read": read,
            "reactions": {}, "sendState": send_state, "entities": "",
            "expireAfterSec": 0, "albumId": "", "spoiler": False,
            "edited": False,
        })

    linche = conv_for("seed-peer-linche")
    eng.call("store.ensureConversation", convId=linche,
             peerId="seed-peer-linche")
    msg(linche, "seed-peer-linche", "你电脑上那个设计稿,发我一份", now - 11 * min_ms)
    msg(linche, me, "稍等,局域网直连很快", now - 9 * min_ms, read=True)
    design = os.path.join(args.data_dir, "新版界面设计稿.zip")
    with open(design, "wb") as f:
        f.write(b"seed")
    msg(linche, me, "", now - 9 * min_ms, kind=2, file_name="新版界面设计稿.zip",
        file_size=126 * 1024 * 1024, file_state=3, file_path=design)
    msg(linche, "seed-peer-linche", "文件收到了,剪贴板也同步过来了",
        now - 2 * min_ms, read=False)
    msg(linche, "seed-peer-linche", "下午我申请协助你看一下设置",
        now - 1 * min_ms, read=False)

    iphone = conv_for("seed-peer-iphone")
    eng.call("store.ensureConversation", convId=iphone,
             peerId="seed-peer-iphone")
    msg(iphone, "seed-peer-iphone", "", now - 27 * min_ms, kind=1,
        file_name="阳台的花.jpg", file_size=int(4.1 * 1024 * 1024),
        file_state=3)
    msg(iphone, "seed-peer-iphone", "", now - 22 * min_ms, kind=2,
        file_name="旅行照片-精选.tar", file_size=int(1.84 * 1024 ** 3),
        file_state=2)
    msg(iphone, me, "照片备份开着,传完告诉我", now - 20 * min_ms)

    group_conv = f"g:{group_id}"
    eng.call("store.ensureConversation", convId=group_conv, peerId=group_id)
    msg(group_conv, "seed-peer-linche", "今晚把照片备份到台式机吧",
        now - day_ms + hour_ms)
    msg(group_conv, me, "好,我开着传输", now - day_ms + hour_ms + min_ms)
    msg(group_conv, "seed-peer-iphone", "备份完成了", now - 3 * hour_ms,
        read=False)

    su = conv_for("seed-peer-suxiaoman")
    eng.call("store.ensureConversation", convId=su,
             peerId="seed-peer-suxiaoman")
    msg(su, "seed-peer-suxiaoman", "", now - day_ms, kind=2,
        file_name="会议纪要-1220.pdf", file_size=int(2.3 * 1024 * 1024),
        file_state=1)
    msg(su, me, "安装包发你了,没收到再说", now - day_ms + 5 * min_ms,
        send_state=2)

    # 真发送路径:离线应落库 + sendState=3(已排队)+ 1 个待投递信封
    outcome = eng.call("sync.sendText", peerId="seed-peer-linche",
                       text="这条经 sync.sendText 发出,应显示已排队待投递")
    sent = outcome["message"]
    print(json.dumps({
        "deviceId": me,
        "peers": [p[0] for p in peers],
        "sendText": {"sendState": sent["sendState"],
                     "outgoing": len(outcome["outgoing"])},
        "summaries": eng.call("store.conversationSummaries",
                              myDeviceId=me),
        "fileStats": eng.call("store.fileStorageStats"),
    }, ensure_ascii=False, indent=1))
    eng.close()


if __name__ == "__main__":
    sys.exit(main())
