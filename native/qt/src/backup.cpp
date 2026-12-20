#include "backup.h"

#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QJsonDocument>
#include <algorithm>
#include <cstring>

namespace backup {

const char *const kFiles[4] = {"littlelaw.db", "identity.crt", "identity.key",
                               "identity.json"};

namespace {

constexpr qint64 kMaxTotal = 200LL * 1024 * 1024;   // 与 Android 壳一致
constexpr qint64 kMaxIdentity = 256LL * 1024;

uint32_t crc32(const QByteArray &data) {
  static uint32_t table[256];
  static bool ready = false;
  if (!ready) {
    for (uint32_t i = 0; i < 256; ++i) {
      uint32_t c = i;
      for (int k = 0; k < 8; ++k)
        c = (c & 1) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
      table[i] = c;
    }
    ready = true;
  }
  uint32_t crc = 0xFFFFFFFFu;
  for (char ch : data)
    crc = table[(crc ^ static_cast<uint8_t>(ch)) & 0xFF] ^ (crc >> 8);
  return crc ^ 0xFFFFFFFFu;
}

void put16(QByteArray &out, uint16_t v) {
  out.push_back(static_cast<char>(v & 0xFF));
  out.push_back(static_cast<char>((v >> 8) & 0xFF));
}
void put32(QByteArray &out, uint32_t v) {
  put16(out, static_cast<uint16_t>(v & 0xFFFF));
  put16(out, static_cast<uint16_t>((v >> 16) & 0xFFFF));
}
uint16_t get16(const QByteArray &in, int pos) {
  return static_cast<uint8_t>(in[pos]) |
         (static_cast<uint16_t>(static_cast<uint8_t>(in[pos + 1])) << 8);
}
uint32_t get32(const QByteArray &in, int pos) {
  return get16(in, pos) | (static_cast<uint32_t>(get16(in, pos + 2)) << 16);
}

// ---- raw inflate(RFC 1951),供读 deflate 条目 ----
struct BitReader {
  const QByteArray &in;
  int pos = 0;   // 字节位置
  uint32_t bitBuf = 0;
  int bitCount = 0;
  bool ok = true;
  int bits(int n) {
    while (bitCount < n) {
      if (pos >= in.size()) {
        ok = false;
        return 0;
      }
      bitBuf |= static_cast<uint32_t>(static_cast<uint8_t>(in[pos++]))
                << bitCount;
      bitCount += 8;
    }
    const int value = static_cast<int>(bitBuf & ((1u << n) - 1));
    bitBuf >>= n;
    bitCount -= n;
    return value;
  }
  void alignByte() {
    const int drop = bitCount % 8;
    bitBuf >>= drop;
    bitCount -= drop;
  }
};

struct Huffman {
  // 规范哈夫曼:按码长计数 + 排序符号,逐位解码。
  int counts[16] = {0};
  QVector<int> symbols;
  bool build(const QVector<int> &lengths) {
    for (int len : lengths) {
      if (len < 0 || len > 15)
        return false;
      counts[len]++;
    }
    if (counts[0] == lengths.size())
      return false;
    int offsets[16] = {0};
    for (int i = 2; i < 16; ++i)
      offsets[i] = offsets[i - 1] + counts[i - 1];
    symbols.resize(lengths.size());
    for (int sym = 0; sym < lengths.size(); ++sym)
      if (lengths[sym] != 0)
        symbols[offsets[lengths[sym]]++] = sym;
    return true;
  }
  int decode(BitReader &reader) const {
    int code = 0, first = 0, index = 0;
    for (int len = 1; len < 16; ++len) {
      code |= reader.bits(1);
      if (!reader.ok)
        return -1;
      const int count = counts[len];
      if (code - first < count)
        return symbols[index + (code - first)];
      index += count;
      first = (first + count) << 1;
      code <<= 1;
    }
    return -1;
  }
};

bool inflate(const QByteArray &in, qint64 expectedSize, QByteArray *out,
             QString *error) {
  static const int kLengthBase[29] = {
      3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
      35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
  static const int kLengthExtra[29] = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1,
                                       1, 1, 2, 2, 2, 2, 3, 3, 3, 3,
                                       4, 4, 4, 4, 5, 5, 5, 5, 0};
  static const int kDistBase[30] = {
      1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129,
      193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097,
      6145, 8193, 12289, 16385, 24577};
  static const int kDistExtra[30] = {0, 0, 0, 0, 1, 1, 2, 2, 3, 3,
                                     4, 4, 5, 5, 6, 6, 7, 7, 8, 8,
                                     9, 9, 10, 10, 11, 11, 12, 12, 13, 13};
  BitReader reader{in};
  out->clear();
  bool finalBlock = false;
  while (!finalBlock) {
    finalBlock = reader.bits(1) != 0;
    const int type = reader.bits(2);
    if (!reader.ok) {
      *error = QStringLiteral("deflate 数据截断");
      return false;
    }
    if (type == 0) {
      reader.alignByte();
      // 对齐后剩余整字节在 bitBuf 中,先取回。
      QByteArray rest;
      while (reader.bitCount >= 8) {
        rest.push_back(static_cast<char>(reader.bitBuf & 0xFF));
        reader.bitBuf >>= 8;
        reader.bitCount -= 8;
      }
      rest += in.mid(reader.pos);
      if (rest.size() < 4) {
        *error = QStringLiteral("deflate 存储块截断");
        return false;
      }
      const int len = get16(rest, 0);
      if (len != (get16(rest, 2) ^ 0xFFFF) || rest.size() < 4 + len) {
        *error = QStringLiteral("deflate 存储块长度校验失败");
        return false;
      }
      *out += rest.mid(4, len);
      // 重建 reader 位置:已消费 4+len 字节(相对 rest 起点)。
      const int consumedFromIn =
          (4 + len) - (rest.size() - (in.size() - reader.pos));
      reader.pos += std::max(0, consumedFromIn);
      reader.bitBuf = 0;
      reader.bitCount = 0;
    } else if (type == 1 || type == 2) {
      Huffman litHuff, distHuff;
      if (type == 1) {
        QVector<int> litLengths(288), distLengths(32, 5);
        for (int i = 0; i < 144; ++i) litLengths[i] = 8;
        for (int i = 144; i < 256; ++i) litLengths[i] = 9;
        for (int i = 256; i < 280; ++i) litLengths[i] = 7;
        for (int i = 280; i < 288; ++i) litLengths[i] = 8;
        if (!litHuff.build(litLengths) || !distHuff.build(distLengths)) {
          *error = QStringLiteral("deflate 固定哈夫曼表构建失败");
          return false;
        }
      } else {
        const int hlit = reader.bits(5) + 257;
        const int hdist = reader.bits(5) + 1;
        const int hclen = reader.bits(4) + 4;
        static const int kOrder[19] = {16, 17, 18, 0, 8, 7, 9, 6, 10,
                                       5, 11, 4, 12, 3, 13, 2, 14, 1, 15};
        QVector<int> codeLengths(19, 0);
        for (int i = 0; i < hclen; ++i)
          codeLengths[kOrder[i]] = reader.bits(3);
        Huffman codeHuff;
        if (!reader.ok || !codeHuff.build(codeLengths)) {
          *error = QStringLiteral("deflate 动态哈夫曼表损坏");
          return false;
        }
        QVector<int> lengths;
        while (lengths.size() < hlit + hdist) {
          const int sym = codeHuff.decode(reader);
          if (sym < 0) {
            *error = QStringLiteral("deflate 码长解码失败");
            return false;
          }
          if (sym < 16) {
            lengths.push_back(sym);
          } else if (sym == 16) {
            if (lengths.isEmpty()) {
              *error = QStringLiteral("deflate 码长重复无前值");
              return false;
            }
            const int repeat = 3 + reader.bits(2);
            for (int i = 0; i < repeat; ++i)
              lengths.push_back(lengths.last());
          } else if (sym == 17) {
            const int repeat = 3 + reader.bits(3);
            for (int i = 0; i < repeat; ++i)
              lengths.push_back(0);
          } else {
            const int repeat = 11 + reader.bits(7);
            for (int i = 0; i < repeat; ++i)
              lengths.push_back(0);
          }
        }
        if (lengths.size() != hlit + hdist) {
          *error = QStringLiteral("deflate 码长数量不符");
          return false;
        }
        if (!litHuff.build(lengths.mid(0, hlit)) ||
            !distHuff.build(lengths.mid(hlit))) {
          *error = QStringLiteral("deflate 哈夫曼表构建失败");
          return false;
        }
      }
      while (true) {
        const int sym = litHuff.decode(reader);
        if (sym < 0) {
          *error = QStringLiteral("deflate 符号解码失败");
          return false;
        }
        if (sym == 256)
          break;
        if (sym < 256) {
          out->push_back(static_cast<char>(sym));
        } else {
          const int lengthIndex = sym - 257;
          if (lengthIndex >= 29) {
            *error = QStringLiteral("deflate 长度符号越界");
            return false;
          }
          const int length =
              kLengthBase[lengthIndex] + reader.bits(kLengthExtra[lengthIndex]);
          const int distSym = distHuff.decode(reader);
          if (distSym < 0 || distSym >= 30) {
            *error = QStringLiteral("deflate 距离符号越界");
            return false;
          }
          const int distance =
              kDistBase[distSym] + reader.bits(kDistExtra[distSym]);
          if (distance > out->size()) {
            *error = QStringLiteral("deflate 回溯距离超出已解数据");
            return false;
          }
          for (int i = 0; i < length; ++i)
            out->push_back((*out)[out->size() - distance]);
        }
        if (out->size() > kMaxTotal) {
          *error = QStringLiteral("解压后超过 %1 MiB 上限")
                       .arg(kMaxTotal / 1024 / 1024);
          return false;
        }
      }
    } else {
      *error = QStringLiteral("deflate 块类型无效");
      return false;
    }
  }
  if (expectedSize >= 0 && out->size() != expectedSize) {
    *error = QStringLiteral("解压大小 %1 与条目声明 %2 不符")
                 .arg(out->size())
                 .arg(expectedSize);
    return false;
  }
  return true;
}

bool isWhitelisted(const QString &name) {
  for (const char *f : kFiles)
    if (name == QLatin1String(f))
      return true;
  return false;
}

} // namespace

QByteArray packZip(const QString &dataDir, QString *error) {
  QByteArray zip;
  struct Central {
    QString name;
    uint32_t crc;
    uint32_t size;
    uint32_t offset;
  };
  QVector<Central> centrals;
  qint64 total = 0;
  for (const char *name : kFiles) {
    QFile file(QDir(dataDir).filePath(QString::fromLatin1(name)));
    if (!file.open(QIODevice::ReadOnly)) {
      *error = QStringLiteral("备份缺少 %1(%2),无法打包")
                   .arg(QString::fromLatin1(name), file.errorString());
      return {};
    }
    const QByteArray data = file.readAll();
    total += data.size();
    if (total > kMaxTotal) {
      *error = QStringLiteral("数据超过 %1 MiB 备份上限")
                   .arg(kMaxTotal / 1024 / 1024);
      return {};
    }
    const uint32_t crc = crc32(data);
    centrals.push_back({QString::fromLatin1(name), crc,
                        static_cast<uint32_t>(data.size()),
                        static_cast<uint32_t>(zip.size())});
    put32(zip, 0x04034b50);
    put16(zip, 20); // version needed
    put16(zip, 0x0800); // UTF-8 文件名
    put16(zip, 0);      // 存储法
    put16(zip, 0);
    put16(zip, 0x21); // 1980-01-01
    put32(zip, crc);
    put32(zip, static_cast<uint32_t>(data.size()));
    put32(zip, static_cast<uint32_t>(data.size()));
    put16(zip, static_cast<uint16_t>(std::strlen(name)));
    put16(zip, 0);
    zip += name;
    zip += data;
  }
  const uint32_t centralStart = static_cast<uint32_t>(zip.size());
  for (const Central &c : centrals) {
    const QByteArray name = c.name.toUtf8();
    put32(zip, 0x02014b50);
    put16(zip, 20);
    put16(zip, 20);
    put16(zip, 0x0800);
    put16(zip, 0);
    put16(zip, 0);
    put16(zip, 0x21);
    put32(zip, c.crc);
    put32(zip, c.size);
    put32(zip, c.size);
    put16(zip, static_cast<uint16_t>(name.size()));
    put16(zip, 0); // extra
    put16(zip, 0); // comment
    put16(zip, 0); // disk
    put16(zip, 0); // internal attrs
    put32(zip, 0); // external attrs
    put32(zip, c.offset);
    zip += name;
  }
  const uint32_t centralSize =
      static_cast<uint32_t>(zip.size()) - centralStart;
  put32(zip, 0x06054b50);
  put16(zip, 0);
  put16(zip, 0);
  put16(zip, static_cast<uint16_t>(centrals.size()));
  put16(zip, static_cast<uint16_t>(centrals.size()));
  put32(zip, centralSize);
  put32(zip, centralStart);
  put16(zip, 0);
  return zip;
}

QMap<QString, QByteArray> unpackZip(const QByteArray &zip, QString *error) {
  QMap<QString, QByteArray> files;
  int pos = 0;
  qint64 total = 0;
  while (pos + 4 <= zip.size()) {
    const uint32_t signature = get32(zip, pos);
    if (signature == 0x02014b50 || signature == 0x06054b50)
      break; // 中央目录/结尾:本地条目已读完
    if (signature != 0x04034b50) {
      *error = QStringLiteral("备份包不是有效 ZIP(偏移 %1 签名异常)").arg(pos);
      return {};
    }
    if (pos + 30 > zip.size()) {
      *error = QStringLiteral("备份 ZIP 条目头截断");
      return {};
    }
    const uint16_t flags = get16(zip, pos + 6);
    const uint16_t method = get16(zip, pos + 8);
    const uint32_t crc = get32(zip, pos + 14);
    const uint32_t compressedSize = get32(zip, pos + 18);
    const uint32_t size = get32(zip, pos + 22);
    const uint16_t nameLen = get16(zip, pos + 26);
    const uint16_t extraLen = get16(zip, pos + 28);
    if (flags & 0x0008) {
      *error = QStringLiteral("备份 ZIP 使用数据描述符,不支持");
      return {};
    }
    if (pos + 30 + nameLen + extraLen > zip.size()) {
      *error = QStringLiteral("备份 ZIP 条目名截断");
      return {};
    }
    const QString name =
        QString::fromUtf8(zip.mid(pos + 30, nameLen));
    const int dataStart = pos + 30 + nameLen + extraLen;
    if (dataStart + static_cast<qint64>(compressedSize) > zip.size()) {
      *error = QStringLiteral("备份 ZIP 条目 %1 数据截断").arg(name);
      return {};
    }
    if (!isWhitelisted(name)) {
      *error = QStringLiteral("备份包含未知条目 %1,拒绝恢复").arg(name);
      return {};
    }
    if (files.contains(name)) {
      *error = QStringLiteral("备份包含重复条目 %1,拒绝恢复").arg(name);
      return {};
    }
    total += size;
    if (total > kMaxTotal) {
      *error = QStringLiteral("备份解压后超过 %1 MiB 上限")
                   .arg(kMaxTotal / 1024 / 1024);
      return {};
    }
    const QByteArray compressed = zip.mid(dataStart, compressedSize);
    QByteArray data;
    if (method == 0) {
      data = compressed;
    } else if (method == 8) {
      if (!inflate(compressed, size, &data, error))
        return {};
    } else {
      *error = QStringLiteral("备份条目 %1 压缩方法 %2 不支持")
                   .arg(name)
                   .arg(method);
      return {};
    }
    if (static_cast<uint32_t>(data.size()) != size || crc32(data) != crc) {
      *error = QStringLiteral("备份条目 %1 校验失败(CRC/大小)").arg(name);
      return {};
    }
    files.insert(name, data);
    pos = dataStart + static_cast<int>(compressedSize);
  }
  if (files.isEmpty()) {
    *error = QStringLiteral("备份包为空或不是 LittleLaw 备份");
    return {};
  }
  return files;
}

bool validate(const QMap<QString, QByteArray> &files, QString *error) {
  for (const char *name : kFiles) {
    if (!files.contains(QString::fromLatin1(name))) {
      *error = QStringLiteral("备份缺少 %1,拒绝恢复(身份三件套必须齐全)")
                   .arg(QString::fromLatin1(name));
      return false;
    }
  }
  for (const char *name : {"identity.crt", "identity.key", "identity.json"}) {
    const QByteArray &data = files[QString::fromLatin1(name)];
    if (data.isEmpty() || data.size() > kMaxIdentity) {
      *error = QStringLiteral("备份 %1 大小异常(%2 字节)")
                   .arg(QString::fromLatin1(name))
                   .arg(data.size());
      return false;
    }
  }
  const QByteArray &db = files[QStringLiteral("littlelaw.db")];
  if (db.size() < 16 || !db.startsWith("SQLite format 3")) {
    *error = QStringLiteral("备份 littlelaw.db 不是 SQLite 数据库");
    return false;
  }
  const QJsonDocument doc =
      QJsonDocument::fromJson(files[QStringLiteral("identity.json")]);
  if (!doc.isObject()) {
    *error = QStringLiteral("备份 identity.json 不是有效 JSON 对象");
    return false;
  }
  return true;
}

bool applyRestore(const QString &dataDir,
                  const QMap<QString, QByteArray> &files, QString *error) {
  QDir dir(dataDir);
  if (!dir.exists() && !dir.mkpath(QStringLiteral("."))) {
    *error = QStringLiteral("数据目录 %1 无法创建").arg(dataDir);
    return false;
  }
  const QString stamp =
      QDateTime::currentDateTime().toString(QStringLiteral("yyyyMMdd-HHmmss"));
  const QString rollbackDir =
      dir.filePath(QStringLiteral("rollback-%1").arg(stamp));
  if (!QDir().mkpath(rollbackDir)) {
    *error = QStringLiteral("回滚目录 %1 无法创建").arg(rollbackDir);
    return false;
  }
  auto rollback = [&]() {
    for (const char *name : kFiles) {
      const QString target = dir.filePath(QString::fromLatin1(name));
      const QString snapshot =
          QDir(rollbackDir).filePath(QString::fromLatin1(name));
      if (QFile::exists(snapshot)) {
        QFile::remove(target);
        QFile::copy(snapshot, target);
      }
    }
  };
  // 快照现有文件(不存在的跳过,回滚时保持不存在由调用方知晓)。
  for (const char *name : kFiles) {
    const QString source = dir.filePath(QString::fromLatin1(name));
    if (QFile::exists(source) &&
        !QFile::copy(source,
                     QDir(rollbackDir).filePath(QString::fromLatin1(name)))) {
      *error = QStringLiteral("快照 %1 失败,未做任何修改")
                   .arg(QString::fromLatin1(name));
      return false;
    }
  }
  for (const char *name : kFiles) {
    const QString target = dir.filePath(QString::fromLatin1(name));
    const QString temp = target + QStringLiteral(".restore-tmp");
    QFile out(temp);
    if (!out.open(QIODevice::WriteOnly | QIODevice::Truncate) ||
        out.write(files[QString::fromLatin1(name)]) !=
            files[QString::fromLatin1(name)].size()) {
      *error = QStringLiteral("写入 %1 失败(%2),已回滚")
                   .arg(QString::fromLatin1(name), out.errorString());
      out.close();
      QFile::remove(temp);
      rollback();
      return false;
    }
    out.close();
    QFile::remove(target);
    if (!QFile::rename(temp, target)) {
      *error = QStringLiteral("替换 %1 失败,已回滚")
                   .arg(QString::fromLatin1(name));
      QFile::remove(temp);
      rollback();
      return false;
    }
  }
  // 旧 WAL/SHM 与新 DB 不匹配,必须清掉。
  QFile::remove(dir.filePath(QStringLiteral("littlelaw.db-wal")));
  QFile::remove(dir.filePath(QStringLiteral("littlelaw.db-shm")));
  return true;
}

} // namespace backup
