#pragma once
// 备份包打包/解包:与 Flutter 版 app/lib/backup.dart 同格式——
// ZIP(littlelaw.db + identity.crt/.key/.json)再经 llcore
// LLBK 口令加密(加解密在 Engine)。ZIP 读写自研(存储法写、
// 存储+deflate 读),不引入 zlib 依赖(Windows 打包无此库)。
#include <QByteArray>
#include <QMap>
#include <QString>

namespace backup {

// 备份内固定四文件(白名单,防路径穿越/混入)。
extern const char *const kFiles[4];

// dataDir 四文件 -> ZIP 字节;缺文件明确报错。
QByteArray packZip(const QString &dataDir, QString *error);
// ZIP 字节 -> 文件名->内容;白名单/重复/未知条目/超限一律拒绝。
QMap<QString, QByteArray> unpackZip(const QByteArray &zip, QString *error);
// 校验解包结果(SQLite 头、identity 三件套齐全、json 可解析)。
bool validate(const QMap<QString, QByteArray> &files, QString *error);
// 落盘恢复:先快照现有四文件到回滚目录,逐个临时文件改名替换,
// 失败自动回滚;成功后清理 WAL/SHM 残留。调用前须停引擎。
bool applyRestore(const QString &dataDir,
                  const QMap<QString, QByteArray> &files, QString *error);

} // namespace backup
