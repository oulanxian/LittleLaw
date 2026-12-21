#include "qrcode.h"

#include <QPointF>
#include <algorithm>
#include <cmath>
#include <cstring>

namespace {

// ---- 纠错块表(ISO/IEC 18004):[版本-1][L,M,Q,H][组] ----
// 每组 {块数, 每块总码字, 每块数据码字};第二组块数 0 = 无。
struct EcGroup {
  int blocks, total, data;
};
constexpr EcGroup kEcTable[15][4][2] = {
    {{{1, 26, 19}, {0, 0, 0}}, {{1, 26, 16}, {0, 0, 0}}, {{1, 26, 13}, {0, 0, 0}}, {{1, 26, 9}, {0, 0, 0}}},          // V1
    {{{1, 44, 34}, {0, 0, 0}}, {{1, 44, 28}, {0, 0, 0}}, {{1, 44, 22}, {0, 0, 0}}, {{1, 44, 16}, {0, 0, 0}}},          // V2
    {{{1, 70, 55}, {0, 0, 0}}, {{1, 70, 44}, {0, 0, 0}}, {{2, 35, 17}, {0, 0, 0}}, {{2, 35, 13}, {0, 0, 0}}},          // V3
    {{{1, 100, 80}, {0, 0, 0}}, {{2, 50, 32}, {0, 0, 0}}, {{2, 50, 24}, {0, 0, 0}}, {{4, 25, 9}, {0, 0, 0}}},          // V4
    {{{1, 134, 108}, {0, 0, 0}}, {{2, 67, 43}, {0, 0, 0}}, {{2, 33, 15}, {2, 34, 16}}, {{2, 33, 11}, {2, 34, 12}}},    // V5
    {{{2, 86, 68}, {0, 0, 0}}, {{4, 43, 27}, {0, 0, 0}}, {{4, 43, 19}, {0, 0, 0}}, {{4, 43, 15}, {0, 0, 0}}},          // V6
    {{{2, 98, 78}, {0, 0, 0}}, {{4, 49, 31}, {0, 0, 0}}, {{2, 32, 14}, {4, 33, 15}}, {{4, 39, 13}, {1, 40, 14}}},      // V7
    {{{2, 121, 97}, {0, 0, 0}}, {{2, 60, 38}, {2, 61, 39}}, {{4, 40, 18}, {2, 41, 19}}, {{4, 40, 14}, {2, 41, 15}}},    // V8
    {{{2, 146, 116}, {0, 0, 0}}, {{3, 58, 36}, {2, 59, 37}}, {{4, 36, 16}, {4, 37, 17}}, {{4, 36, 12}, {4, 37, 13}}},  // V9
    {{{2, 86, 68}, {2, 87, 69}}, {{4, 69, 43}, {1, 70, 44}}, {{6, 43, 19}, {2, 44, 20}}, {{6, 43, 15}, {2, 44, 16}}},  // V10
    {{{4, 101, 81}, {0, 0, 0}}, {{1, 80, 50}, {4, 81, 51}}, {{4, 50, 22}, {4, 51, 23}}, {{3, 36, 12}, {8, 37, 13}}},   // V11
    {{{2, 116, 92}, {2, 117, 93}}, {{6, 58, 36}, {2, 59, 37}}, {{4, 46, 20}, {6, 47, 21}}, {{7, 42, 14}, {4, 43, 15}}}, // V12
    {{{4, 133, 107}, {0, 0, 0}}, {{8, 59, 37}, {1, 60, 38}}, {{8, 44, 20}, {4, 45, 21}}, {{12, 33, 11}, {4, 34, 12}}}, // V13
    {{{3, 145, 115}, {1, 146, 116}}, {{4, 64, 40}, {5, 65, 41}}, {{11, 36, 16}, {5, 37, 17}}, {{11, 36, 12}, {5, 37, 13}}}, // V14
    {{{5, 109, 87}, {1, 110, 88}}, {{5, 65, 41}, {5, 66, 42}}, {{5, 54, 24}, {7, 55, 25}}, {{11, 36, 12}, {7, 37, 13}}},   // V15
};

// 对齐图案中心坐标(版本 2-15;V1 无)。
const QVector<int> &alignmentCenters(int version) {
  static const QVector<QVector<int>> table = {
      {},                 // V1
      {6, 18},            // V2
      {6, 22},            // V3
      {6, 26},            // V4
      {6, 30},            // V5
      {6, 34},            // V6
      {6, 22, 38},        // V7
      {6, 24, 42},        // V8
      {6, 26, 46},        // V9
      {6, 28, 50},        // V10
      {6, 30, 54},        // V11
      {6, 32, 58},        // V12
      {6, 34, 62},        // V13
      {6, 26, 46, 66},    // V14
      {6, 26, 48, 70},    // V15
  };
  return table[version - 1];
}

int dataCodewords(int version, int ecIndex) {
  int sum = 0;
  for (const auto &g : kEcTable[version - 1][ecIndex])
    sum += g.blocks * g.data;
  return sum;
}

// ---- GF(256) 运算(本原多项式 0x11D) ----
struct Gf {
  uint8_t exp_[512];
  uint8_t log_[256];
  Gf() {
    int x = 1;
    for (int i = 0; i < 255; ++i) {
      exp_[i] = static_cast<uint8_t>(x);
      log_[x] = static_cast<uint8_t>(i);
      x <<= 1;
      if (x & 0x100)
        x ^= 0x11D;
    }
    for (int i = 255; i < 512; ++i)
      exp_[i] = exp_[i - 255];
  }
  uint8_t mul(uint8_t a, uint8_t b) const {
    if (!a || !b)
      return 0;
    return exp_[log_[a] + log_[b]];
  }
  uint8_t div(uint8_t a, uint8_t b) const {
    if (!a)
      return 0;
    return exp_[log_[a] - log_[b] + 255];
  }
  uint8_t pow(uint8_t a, int p) const {
    if (!a)
      return 0;
    return exp_[(log_[a] * p) % 255];
  }
};
const Gf &gf() {
  static const Gf instance;
  return instance;
}

// RS 生成多项式(次数 degree),系数降幂。
QVector<uint8_t> rsGenerator(int degree) {
  QVector<uint8_t> poly = {1};
  for (int i = 0; i < degree; ++i) {
    QVector<uint8_t> next(poly.size() + 1, 0);
    for (int j = 0; j < poly.size(); ++j) {
      next[j] ^= gf().mul(poly[j], gf().exp_[i]);
      next[j + 1] ^= poly[j];
    }
    poly = next;
  }
  // poly 为升幂;转降幂返回(首项系数 1)。
  std::reverse(poly.begin(), poly.end());
  return poly;
}

QVector<uint8_t> rsEncode(const QVector<uint8_t> &data, int ecLen) {
  const QVector<uint8_t> gen = rsGenerator(ecLen);
  QVector<uint8_t> rem(ecLen, 0);
  for (uint8_t byte : data) {
    const uint8_t factor = byte ^ rem[0];
    rem.removeFirst();
    rem.push_back(0);
    for (int i = 0; i < ecLen; ++i)
      rem[i] ^= gf().mul(gen[i + 1], factor);
  }
  return rem;
}

// RS 纠错:msg = data+ec,原地修正;成功返回 true。
bool rsCorrect(QVector<uint8_t> &msg, int ecLen) {
  const int n = msg.size();
  // 伴随式 S_i = msg(α^i), i=0..ecLen-1
  QVector<uint8_t> synd(ecLen, 0);
  bool clean = true;
  for (int i = 0; i < ecLen; ++i) {
    uint8_t s = 0;
    for (uint8_t byte : msg)
      s = gf().mul(s, gf().exp_[i]) ^ byte;
    synd[i] = s;
    if (s)
      clean = false;
  }
  if (clean)
    return true;
  // Berlekamp-Massey 求错误定位多项式(升幂系数)。
  QVector<uint8_t> errLoc = {1};
  QVector<uint8_t> oldLoc = {1};
  for (int i = 0; i < ecLen; ++i) {
    uint8_t delta = synd[i];
    for (int j = 1; j < errLoc.size(); ++j)
      delta ^= gf().mul(errLoc[errLoc.size() - 1 - j], synd[i - j]);
    oldLoc.push_back(0);
    if (delta != 0) {
      if (oldLoc.size() > errLoc.size()) {
        QVector<uint8_t> newLoc;
        const uint8_t scale = gf().div(delta, 1);
        for (uint8_t c : oldLoc)
          newLoc.push_back(gf().mul(c, scale));
        // 与 errLoc 对齐(升幂,低位对齐需右对齐补零)
        // errLoc/oldLoc 均以最高次项在前存储(见下方约定)。
        oldLoc = errLoc;
        // oldLoc 缩放为 1/delta
        for (uint8_t &c : oldLoc)
          c = gf().div(c, delta);
        errLoc = newLoc;
      }
      // errLoc += delta * oldLoc(右对齐)
      if (oldLoc.size() > errLoc.size())
        errLoc = QVector<uint8_t>(oldLoc.size() - errLoc.size(), 0) + errLoc;
      const int offset = errLoc.size() - oldLoc.size();
      for (int j = 0; j < oldLoc.size(); ++j)
        errLoc[offset + j] ^= gf().mul(delta, oldLoc[j]);
    }
  }
  while (errLoc.size() > 1 && errLoc.first() == 0)
    errLoc.removeFirst();
  const int errCount = errLoc.size() - 1;
  if (errCount <= 0 || errCount * 2 > ecLen)
    return false;
  // Chien 搜索错误位置:位置 p(距末尾)满足 errLoc(α^-p)=0。
  QVector<int> errPos;
  for (int i = 0; i < n; ++i) {
    uint8_t sum = 0;
    const int power = n - 1 - i;
    for (int j = 0; j < errLoc.size(); ++j) {
      const int deg = errLoc.size() - 1 - j;
      sum ^= gf().mul(errLoc[j],
                      gf().exp_[((255 - power) * deg) % 255]);
    }
    if (sum == 0)
      errPos.push_back(i);
  }
  if (errPos.size() != errCount)
    return false;
  // Forney:错误评估多项式 Ω = (S * Λ) mod x^ecLen。
  // S 升幂(synd[0] 为常数项),Λ 升幂(errLoc 反转)。
  QVector<uint8_t> lambda(errLoc.size());
  for (int i = 0; i < errLoc.size(); ++i)
    lambda[i] = errLoc[errLoc.size() - 1 - i];
  QVector<uint8_t> omega(ecLen, 0);
  for (int i = 0; i < ecLen; ++i) {
    uint8_t s = 0;
    for (int j = 0; j <= i && j < lambda.size(); ++j)
      s ^= gf().mul(lambda[j], synd[i - j]);
    omega[i] = s;
  }
  for (int pos : errPos) {
    const int power = n - 1 - pos; // X = α^power
    const uint8_t xInv = gf().exp_[(255 - power) % 255];
    // Ω(X^-1)
    uint8_t num = 0;
    uint8_t xPow = 1;
    for (int i = 0; i < ecLen; ++i) {
      num ^= gf().mul(omega[i], xPow);
      xPow = gf().mul(xPow, xInv);
    }
    // Λ'(X^-1):奇次项系数
    uint8_t den = 0;
    xPow = 1;
    for (int i = 1; i < lambda.size(); i += 2) {
      // (xInv)^(i-1)
      uint8_t p = 1;
      for (int k = 0; k < i - 1; ++k)
        p = gf().mul(p, xInv);
      den ^= gf().mul(lambda[i], p);
    }
    if (den == 0)
      return false;
    // 误差值 = X * Ω(X^-1) / Λ'(X^-1)(生成元首根 α^0)
    const uint8_t magnitude =
        gf().mul(gf().exp_[power % 255], gf().div(num, den));
    msg[pos] ^= magnitude;
  }
  // 复核伴随式。
  for (int i = 0; i < ecLen; ++i) {
    uint8_t s = 0;
    for (uint8_t byte : msg)
      s = gf().mul(s, gf().exp_[i]) ^ byte;
    if (s)
      return false;
  }
  return true;
}

// ---- 矩阵构建(编码与解码共用功能图案标记) ----
struct Matrix {
  int size = 0;
  QVector<QVector<int8_t>> cell; // -1 未定,0 白,1 黑
  QVector<QVector<bool>> func;
  explicit Matrix(int version) {
    size = version * 4 + 17;
    cell = QVector<QVector<int8_t>>(size, QVector<int8_t>(size, -1));
    func = QVector<QVector<bool>>(size, QVector<bool>(size, false));
  }
  void set(int x, int y, bool dark, bool isFunc = true) {
    if (x < 0 || y < 0 || x >= size || y >= size)
      return;
    cell[y][x] = dark ? 1 : 0;
    if (isFunc)
      func[y][x] = true;
  }
};

void drawFunctionPatterns(Matrix &m, int version) {
  const int size = m.size;
  // 时序图案
  for (int i = 0; i < size; ++i) {
    m.set(6, i, i % 2 == 0);
    m.set(i, 6, i % 2 == 0);
  }
  // 定位图案 + 分隔符
  auto finder = [&m](int cx, int cy) {
    for (int dy = -4; dy <= 4; ++dy) {
      for (int dx = -4; dx <= 4; ++dx) {
        const int dist = std::max(std::abs(dx), std::abs(dy));
        m.set(cx + dx, cy + dy, dist != 2 && dist != 4);
      }
    }
  };
  finder(3, 3);
  finder(size - 4, 3);
  finder(3, size - 4);
  // 对齐图案
  const QVector<int> &centers = alignmentCenters(version);
  for (int cy : centers) {
    for (int cx : centers) {
      // 跳过与定位图案重叠的三个角
      const bool corner = (cx == centers.first() && cy == centers.first()) ||
                          (cx == centers.first() && cy == centers.last()) ||
                          (cx == centers.last() && cy == centers.first());
      if (corner)
        continue;
      for (int dy = -2; dy <= 2; ++dy)
        for (int dx = -2; dx <= 2; ++dx)
          m.set(cx + dx, cy + dy, std::max(std::abs(dx), std::abs(dy)) != 1);
    }
  }
  // 格式信息占位(先标记功能区,值后填)
  for (int i = 0; i < 9; ++i) {
    m.set(8, i, false);
    m.set(i, 8, false);
  }
  for (int i = 0; i < 8; ++i) {
    m.set(size - 1 - i, 8, false);
    m.set(8, size - 1 - i, false);
  }
  m.set(8, size - 8, true); // 暗模块
  // 版本信息(V>=7)
  if (version >= 7) {
    for (int i = 0; i < 6; ++i) {
      for (int j = 0; j < 3; ++j) {
        m.set(size - 11 + j, i, false);
        m.set(i, size - 11 + j, false);
      }
    }
  }
}

int formatBits(int ecIndex, int mask) {
  // ecIndex L,M,Q,H -> 格式信息纠错指示位 L=01,M=00,Q=11,H=10
  static const int ecBits[4] = {1, 0, 3, 2};
  const int data = (ecBits[ecIndex] << 3) | mask;
  int rem = data;
  for (int i = 0; i < 10; ++i)
    rem = (rem << 1) ^ ((rem >> 9) * 0x537);
  return ((data << 10) | rem) ^ 0x5412;
}

void drawFormatBits(Matrix &m, int ecIndex, int mask) {
  const int bits = formatBits(ecIndex, mask);
  const int size = m.size;
  auto bit = [bits](int i) { return ((bits >> i) & 1) != 0; };
  for (int i = 0; i <= 5; ++i)
    m.set(8, i, bit(i));
  m.set(8, 7, bit(6));
  m.set(8, 8, bit(7));
  m.set(7, 8, bit(8));
  for (int i = 9; i < 15; ++i)
    m.set(14 - i, 8, bit(i));
  for (int i = 0; i < 8; ++i)
    m.set(size - 1 - i, 8, bit(i));
  for (int i = 8; i < 15; ++i)
    m.set(8, size - 15 + i, bit(i));
  m.set(8, size - 8, true);
}

void drawVersionBits(Matrix &m, int version) {
  if (version < 7)
    return;
  int rem = version;
  for (int i = 0; i < 12; ++i)
    rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
  const int bits = (version << 12) | rem;
  for (int i = 0; i < 18; ++i) {
    const bool dark = ((bits >> i) & 1) != 0;
    m.set(m.size - 11 + i % 3, i / 3, dark);
    m.set(i / 3, m.size - 11 + i % 3, dark);
  }
}

bool maskBit(int mask, int x, int y) {
  switch (mask) {
  case 0: return (x + y) % 2 == 0;
  case 1: return y % 2 == 0;
  case 2: return x % 3 == 0;
  case 3: return (x + y) % 3 == 0;
  case 4: return (x / 3 + y / 2) % 2 == 0;
  case 5: return (x * y) % 2 + (x * y) % 3 == 0;
  case 6: return ((x * y) % 2 + (x * y) % 3) % 2 == 0;
  default: return ((x + y) % 2 + (x * y) % 3) % 2 == 0;
  }
}

void placeData(Matrix &m, const QVector<uint8_t> &codewords, int mask) {
  const int size = m.size;
  int bitIndex = 0;
  const int totalBits = codewords.size() * 8;
  for (int right = size - 1; right >= 1; right -= 2) {
    if (right == 6)
      right = 5;
    for (int vert = 0; vert < size; ++vert) {
      for (int j = 0; j < 2; ++j) {
        const int x = right - j;
        const bool upward = ((right + 1) & 2) == 0;
        const int y = upward ? size - 1 - vert : vert;
        if (m.func[y][x])
          continue;
        bool dark = false;
        if (bitIndex < totalBits) {
          dark = ((codewords[bitIndex / 8] >> (7 - bitIndex % 8)) & 1) != 0;
          ++bitIndex;
        }
        if (maskBit(mask, x, y))
          dark = !dark;
        m.cell[y][x] = dark ? 1 : 0;
      }
    }
  }
}

int penaltyScore(const Matrix &m) {
  const int size = m.size;
  int score = 0;
  // 规则1:同色连续 >=5
  for (int y = 0; y < size; ++y) {
    int run = 1;
    for (int x = 1; x < size; ++x) {
      if (m.cell[y][x] == m.cell[y][x - 1]) {
        ++run;
      } else {
        if (run >= 5)
          score += 3 + (run - 5);
        run = 1;
      }
    }
    if (run >= 5)
      score += 3 + (run - 5);
  }
  for (int x = 0; x < size; ++x) {
    int run = 1;
    for (int y = 1; y < size; ++y) {
      if (m.cell[y][x] == m.cell[y - 1][x]) {
        ++run;
      } else {
        if (run >= 5)
          score += 3 + (run - 5);
        run = 1;
      }
    }
    if (run >= 5)
      score += 3 + (run - 5);
  }
  // 规则2:2x2 同色块
  for (int y = 0; y < size - 1; ++y)
    for (int x = 0; x < size - 1; ++x)
      if (m.cell[y][x] == m.cell[y][x + 1] &&
          m.cell[y][x] == m.cell[y + 1][x] &&
          m.cell[y][x] == m.cell[y + 1][x + 1])
        score += 3;
  // 规则3:定位图案式样 1011101 前后四白
  auto patternPenalty = [&m, size](bool horizontal) {
    int s = 0;
    for (int a = 0; a < size; ++a) {
      int runHistory[7] = {0, 0, 0, 0, 0, 0, 0};
      int runColor = -1;
      int runLen = 0;
      auto cellAt = [&](int b) {
        return horizontal ? m.cell[a][b] : m.cell[b][a];
      };
      for (int b = 0; b < size; ++b) {
        const int c = cellAt(b);
        if (c == runColor) {
          ++runLen;
        } else {
          // 移入历史
          for (int k = 6; k > 0; --k)
            runHistory[k] = runHistory[k - 1];
          runHistory[0] = runLen;
          if (runColor == 0) {
            // 白段结束时检查式样(历史含当前白段前的黑白交替)
            const int n = runHistory[1];
            if (n > 0 && runHistory[2] == n && runHistory[3] == n * 3 &&
                runHistory[4] == n && runHistory[5] == n &&
                (runHistory[0] >= n * 4 || runHistory[6] >= n * 4))
              s += 40;
          }
          runColor = c;
          runLen = 1;
        }
      }
      // 行尾:虚拟白段
      for (int k = 6; k > 0; --k)
        runHistory[k] = runHistory[k - 1];
      runHistory[0] = runLen;
      if (runColor == 0) {
        const int n = runHistory[1];
        if (n > 0 && runHistory[2] == n && runHistory[3] == n * 3 &&
            runHistory[4] == n && runHistory[5] == n &&
            (runHistory[0] >= n * 4 || runHistory[6] >= n * 4))
          s += 40;
      } else {
        // 黑段结尾 + 虚拟四白
        for (int k = 6; k > 0; --k)
          runHistory[k] = runHistory[k - 1];
        runHistory[0] = size; // 足够长的白
        const int n = runHistory[2];
        if (n > 0 && runHistory[1] == n && runHistory[3] == n * 3 &&
            runHistory[4] == n && runHistory[5] == n &&
            runHistory[0] >= n * 4)
          s += 40;
      }
    }
    return s;
  };
  score += patternPenalty(true) + patternPenalty(false);
  // 规则4:黑模块比例偏离 50%
  int dark = 0;
  for (const auto &row : m.cell)
    for (int8_t c : row)
      if (c == 1)
        ++dark;
  const int total = size * size;
  const double percent = dark * 100.0 / total;
  const int k = static_cast<int>(std::ceil(std::abs(percent - 50) / 5)) - 1;
  if (k > 0)
    score += k * 10;
  return score;
}

struct BitBuffer {
  QVector<bool> bits;
  void append(uint32_t value, int length) {
    for (int i = length - 1; i >= 0; --i)
      bits.push_back(((value >> i) & 1) != 0);
  }
};

} // namespace

namespace qr {

QVector<QVector<bool>> encodeMatrix(const QString &text, QString *error) {
  const QByteArray bytes = text.toUtf8();
  // 选版本:字节模式,M 级;V>=10 长度字段 16 位,否则 8 位。
  int version = -1;
  for (int v = 1; v <= 15; ++v) {
    const int capacityBits = dataCodewords(v, 1) * 8;
    const int headerBits = 4 + (v >= 10 ? 16 : 8);
    if (headerBits + bytes.size() * 8 <= capacityBits) {
      version = v;
      break;
    }
  }
  if (version < 0) {
    if (error)
      *error = QStringLiteral("内容过长(%1 字节),超过 QR V15-M 容量")
                   .arg(bytes.size());
    return {};
  }
  BitBuffer buffer;
  buffer.append(0x4, 4); // 字节模式
  buffer.append(static_cast<uint32_t>(bytes.size()), version >= 10 ? 16 : 8);
  for (char c : bytes)
    buffer.append(static_cast<uint8_t>(c), 8);
  const int capacityBits = dataCodewords(version, 1) * 8;
  const int terminator = std::min(4, capacityBits - int(buffer.bits.size()));
  buffer.append(0, terminator);
  while (buffer.bits.size() % 8 != 0)
    buffer.bits.push_back(false);
  static const uint8_t padBytes[2] = {0xEC, 0x11};
  for (int i = 0; buffer.bits.size() < capacityBits; ++i)
    buffer.append(padBytes[i % 2], 8);
  QVector<uint8_t> data;
  for (int i = 0; i < buffer.bits.size(); i += 8) {
    uint8_t byte = 0;
    for (int j = 0; j < 8; ++j)
      byte = static_cast<uint8_t>((byte << 1) | (buffer.bits[i + j] ? 1 : 0));
    data.push_back(byte);
  }
  // 分块 + RS + 交织
  QVector<QVector<uint8_t>> dataBlocks, ecBlocks;
  int offset = 0;
  for (const auto &g : kEcTable[version - 1][1]) {
    for (int b = 0; b < g.blocks; ++b) {
      QVector<uint8_t> block = data.mid(offset, g.data);
      offset += g.data;
      dataBlocks.push_back(block);
      ecBlocks.push_back(rsEncode(block, g.total - g.data));
    }
  }
  QVector<uint8_t> codewords;
  int maxData = 0, maxEc = 0;
  for (const auto &b : dataBlocks)
    maxData = std::max(maxData, int(b.size()));
  for (const auto &b : ecBlocks)
    maxEc = std::max(maxEc, int(b.size()));
  for (int i = 0; i < maxData; ++i)
    for (const auto &b : dataBlocks)
      if (i < b.size())
        codewords.push_back(b[i]);
  for (int i = 0; i < maxEc; ++i)
    for (const auto &b : ecBlocks)
      if (i < b.size())
        codewords.push_back(b[i]);

  // 选掩码(惩罚分最低)
  Matrix best(version);
  int bestScore = -1;
  for (int mask = 0; mask < 8; ++mask) {
    Matrix m(version);
    drawFunctionPatterns(m, version);
    placeData(m, codewords, mask);
    drawFormatBits(m, 1, mask);
    drawVersionBits(m, version);
    const int score = penaltyScore(m);
    if (bestScore < 0 || score < bestScore) {
      bestScore = score;
      best = m;
    }
  }
  QVector<QVector<bool>> result(best.size, QVector<bool>(best.size, false));
  for (int y = 0; y < best.size; ++y)
    for (int x = 0; x < best.size; ++x)
      result[y][x] = best.cell[y][x] == 1;
  return result;
}

QImage encodeImage(const QString &text, int sizePx, QString *error) {
  const QVector<QVector<bool>> matrix = encodeMatrix(text, error);
  if (matrix.isEmpty())
    return {};
  const int modules = matrix.size() + 4; // 含 2 模块静区
  const int scale = std::max(1, sizePx / modules);
  const int px = modules * scale;
  QImage image(px, px, QImage::Format_RGB32);
  image.fill(Qt::white);
  for (int y = 0; y < matrix.size(); ++y)
    for (int x = 0; x < matrix.size(); ++x)
      if (matrix[y][x])
        for (int dy = 0; dy < scale; ++dy)
          for (int dx = 0; dx < scale; ++dx)
            image.setPixel((x + 2) * scale + dx, (y + 2) * scale + dy,
                           qRgb(0, 0, 0));
  return image;
}

} // namespace qr

// ---------------------------------------------------------------- 解码
namespace {

// 灰度图 + 自适应二值化(局部均值,窗口约 1/16 边长)
struct BinaryImage {
  int w = 0, h = 0;
  QVector<uint8_t> dark; // 1=黑
  bool at(int x, int y) const {
    if (x < 0 || y < 0 || x >= w || y >= h)
      return false;
    return dark[y * w + x] != 0;
  }
};

BinaryImage binarize(const QImage &image) {
  const QImage gray = image.convertToFormat(QImage::Format_Grayscale8);
  BinaryImage out;
  out.w = gray.width();
  out.h = gray.height();
  QVector<int> integral((out.w + 1) * (out.h + 1), 0);
  for (int y = 0; y < out.h; ++y) {
    int rowSum = 0;
    const uint8_t *line = gray.constScanLine(y);
    for (int x = 0; x < out.w; ++x) {
      rowSum += line[x];
      integral[(y + 1) * (out.w + 1) + x + 1] =
          integral[y * (out.w + 1) + x + 1] + rowSum;
    }
  }
  const int radius = std::max(8, std::min(out.w, out.h) / 16);
  out.dark.resize(out.w * out.h);
  for (int y = 0; y < out.h; ++y) {
    const uint8_t *line = gray.constScanLine(y);
    const int y0 = std::max(0, y - radius), y1 = std::min(out.h - 1, y + radius);
    for (int x = 0; x < out.w; ++x) {
      const int x0 = std::max(0, x - radius), x1 = std::min(out.w - 1, x + radius);
      const int sum = integral[(y1 + 1) * (out.w + 1) + x1 + 1] -
                      integral[y0 * (out.w + 1) + x1 + 1] -
                      integral[(y1 + 1) * (out.w + 1) + x0] +
                      integral[y0 * (out.w + 1) + x0];
      const int count = (x1 - x0 + 1) * (y1 - y0 + 1);
      const int mean = sum / count;
      out.dark[y * out.w + x] = line[x] < mean - 10 ? 1 : 0;
    }
  }
  return out;
}


BinaryImage binarizeOtsu(const QImage &image) {
  const QImage gray = image.convertToFormat(QImage::Format_Grayscale8);
  BinaryImage out;
  out.w = gray.width();
  out.h = gray.height();
  long hist[256] = {0};
  for (int y = 0; y < out.h; ++y) {
    const uint8_t *line = gray.constScanLine(y);
    for (int x = 0; x < out.w; ++x)
      hist[line[x]]++;
  }
  const long total = long(out.w) * out.h;
  double sum = 0;
  for (int i = 0; i < 256; ++i) sum += i * hist[i];
  double sumB = 0; long wB = 0; double best = -1; int threshold = 128;
  for (int i = 0; i < 256; ++i) {
    wB += hist[i];
    if (wB == 0) continue;
    const long wF = total - wB;
    if (wF == 0) break;
    sumB += i * hist[i];
    const double mB = sumB / wB, mF = (sum - sumB) / wF;
    const double between = double(wB) * wF * (mB - mF) * (mB - mF);
    if (between > best) { best = between; threshold = i; }
  }
  out.dark.resize(out.w * out.h);
  for (int y = 0; y < out.h; ++y) {
    const uint8_t *line = gray.constScanLine(y);
    for (int x = 0; x < out.w; ++x)
      out.dark[y * out.w + x] = line[x] <= threshold ? 1 : 0;
  }
  return out;
}

struct FinderCandidate {
  QPointF center;
  double moduleSize = 0;
  int count = 0;
};

// 扫描行找 1:1:3:1:1 黑白黑白黑式样,交叉验证列方向后聚类。
QVector<FinderCandidate> findFinders(const BinaryImage &img) {
  QVector<FinderCandidate> found;
  auto checkRatio = [](const int counts[5]) {
    int total = 0;
    for (int i = 0; i < 5; ++i)
      total += counts[i];
    if (total < 7)
      return false;
    const double module = total / 7.0;
    const double tolerance = module * 0.75;
    return std::abs(counts[0] - module) < tolerance &&
           std::abs(counts[1] - module) < tolerance &&
           std::abs(counts[2] - module * 3) < tolerance * 3 &&
           std::abs(counts[3] - module) < tolerance &&
           std::abs(counts[4] - module) < tolerance;
  };
  for (int y = 0; y < img.h; ++y) {
    int counts[5] = {0, 0, 0, 0, 0};
    int state = 0; // 当前段索引,0/2/4 黑,1/3 白
    for (int x = 0; x < img.w; ++x) {
      const bool dark = img.at(x, y);
      if (state == 0 && counts[0] == 0 && !dark)
        continue; // 跳过行首白边
      const bool wantDark = state % 2 == 0;
      if (dark == wantDark) {
        counts[state]++;
      } else {
        if (state == 4) {
          if (checkRatio(counts)) {
            const int total = counts[0] + counts[1] + counts[2] + counts[3] +
                              counts[4];
            const double cx = x - counts[4] - counts[3] - counts[2] / 2.0;
            const double module = total / 7.0;
            // 列方向交叉验证
            int colCounts[5] = {0, 0, 0, 0, 0};
            int colState = 2;
            const int ix = static_cast<int>(cx);
            for (int yy = y; yy >= 0 && img.at(ix, yy); --yy)
              colCounts[2]++;
            for (int yy = y - colCounts[2]; yy >= 0 && !img.at(ix, yy); --yy)
              colCounts[1]++;
            for (int yy = y - colCounts[2] - colCounts[1];
                 yy >= 0 && img.at(ix, yy); --yy)
              colCounts[0]++;
            for (int yy = y + 1; yy < img.h && img.at(ix, yy); ++yy)
              colCounts[2]++;
            const int belowStart = y + 1 + (colCounts[2] -
                (y - (y - colCounts[2]))); // 近似:从中心下行
            (void)belowStart;
            int yy = y + 1;
            while (yy < img.h && img.at(ix, yy))
              ++yy;
            for (; yy < img.h && !img.at(ix, yy); ++yy)
              colCounts[3]++;
            for (; yy < img.h && img.at(ix, yy); ++yy)
              colCounts[4]++;
            (void)colState;
            if (checkRatio(colCounts)) {
              const double cy = yy - colCounts[4] - colCounts[3] -
                                colCounts[2] / 2.0;
              bool merged = false;
              for (auto &f : found) {
                if (std::abs(f.center.x() - cx) < module * 2 &&
                    std::abs(f.center.y() - cy) < module * 2) {
                  f.center = (f.center * f.count + QPointF(cx, cy)) /
                             (f.count + 1);
                  f.moduleSize =
                      (f.moduleSize * f.count + module) / (f.count + 1);
                  f.count++;
                  merged = true;
                  break;
                }
              }
              if (!merged)
                found.push_back({QPointF(cx, cy), module, 1});
            }
          }
          // 滑动窗口:丢弃前两段
          counts[0] = counts[2];
          counts[1] = counts[3];
          counts[2] = counts[4];
          counts[3] = 1;
          counts[4] = 0;
          state = 3;
        } else {
          ++state;
          counts[state] = 1;
        }
      }
    }
  }
  // 只留计数较高的候选(真定位图案会被多行命中)
  std::sort(found.begin(), found.end(),
            [](const FinderCandidate &a, const FinderCandidate &b) {
              return a.count > b.count;
            });
  if (found.size() > 12)
    found.resize(12);
  return found;
}

double dist2(const QPointF &a, const QPointF &b) {
  const double dx = a.x() - b.x(), dy = a.y() - b.y();
  return dx * dx + dy * dy;
}

// 四点透视变换(模块坐标 -> 像素坐标),解 8 元线性方程。
struct Homography {
  double h[9];
  bool valid = false;
  QPointF map(double x, double y) const {
    const double d = h[6] * x + h[7] * y + h[8];
    return QPointF((h[0] * x + h[1] * y + h[2]) / d,
                   (h[3] * x + h[4] * y + h[5]) / d);
  }
};

Homography solveHomography(const QPointF src[4], const QPointF dst[4]) {
  double a[8][9] = {};
  for (int i = 0; i < 4; ++i) {
    const double x = src[i].x(), y = src[i].y();
    const double u = dst[i].x(), v = dst[i].y();
    a[i * 2][0] = x; a[i * 2][1] = y; a[i * 2][2] = 1;
    a[i * 2][6] = -u * x; a[i * 2][7] = -u * y; a[i * 2][8] = u;
    a[i * 2 + 1][3] = x; a[i * 2 + 1][4] = y; a[i * 2 + 1][5] = 1;
    a[i * 2 + 1][6] = -v * x; a[i * 2 + 1][7] = -v * y; a[i * 2 + 1][8] = v;
  }
  for (int col = 0; col < 8; ++col) {
    int pivot = col;
    for (int row = col + 1; row < 8; ++row)
      if (std::abs(a[row][col]) > std::abs(a[pivot][col]))
        pivot = row;
    if (std::abs(a[pivot][col]) < 1e-12)
      return {};
    if (pivot != col)
      for (int j = 0; j < 9; ++j)
        std::swap(a[pivot][j], a[col][j]);
    const double div = a[col][col];
    for (int j = col; j < 9; ++j)
      a[col][j] /= div;
    for (int row = 0; row < 8; ++row) {
      if (row == col)
        continue;
      const double factor = a[row][col];
      for (int j = col; j < 9; ++j)
        a[row][j] -= factor * a[col][j];
    }
  }
  Homography result;
  for (int i = 0; i < 8; ++i)
    result.h[i] = a[i][8];
  result.h[8] = 1;
  result.valid = true;
  return result;
}

// 采样模块矩阵并解码;成功填 text 返回 true。
bool decodeMatrix(const QVector<QVector<bool>> &modules, QString *text,
                  QString *error) {
  const int size = modules.size();
  if (size < 21 || (size - 17) % 4 != 0) {
    if (error)
      *error = QStringLiteral("二维码尺寸异常(%1 模块)").arg(size);
    return false;
  }
  const int version = (size - 17) / 4;
  if (version > 15) {
    if (error)
      *error = QStringLiteral("二维码版本 %1 超出支持范围(1-15)").arg(version);
    return false;
  }
  // 格式信息:两处各读 15 位,与 32 种合法值比汉明距离。
  auto readFormat = [&modules, size](bool second) {
    int bits = 0;
    if (!second) {
      for (int i = 0; i <= 5; ++i)
        bits |= (modules[i][8] ? 1 : 0) << i;
      bits |= (modules[7][8] ? 1 : 0) << 6;
      bits |= (modules[8][8] ? 1 : 0) << 7;
      bits |= (modules[8][7] ? 1 : 0) << 8;
      for (int i = 9; i < 15; ++i)
        bits |= (modules[8][14 - i] ? 1 : 0) << i;
    } else {
      for (int i = 0; i < 8; ++i)
        bits |= (modules[8][size - 1 - i] ? 1 : 0) << i;
      for (int i = 8; i < 15; ++i)
        bits |= (modules[size - 15 + i][8] ? 1 : 0) << i;
    }
    return bits;
  };
  int bestEc = -1, bestMask = -1, bestDist = 16;
  for (int copy = 0; copy < 2; ++copy) {
    const int bits = readFormat(copy == 1);
    for (int ec = 0; ec < 4; ++ec) {
      for (int mask = 0; mask < 8; ++mask) {
        const int diff = bits ^ formatBits(ec, mask);
        int dist = 0;
        for (unsigned v = static_cast<unsigned>(diff); v; v >>= 1)
          dist += int(v & 1u);
        if (dist < bestDist) {
          bestDist = dist;
          bestEc = ec;
          bestMask = mask;
        }
      }
    }
  }
  if (bestDist > 3) {
    if (error)
      *error = QStringLiteral("格式信息损坏,无法识别纠错级别/掩码");
    return false;
  }
  // 提取码字(去掩码,跳功能区)
  Matrix funcMark(version);
  drawFunctionPatterns(funcMark, version);
  QVector<uint8_t> codewords;
  int current = 0, bitCount = 0;
  for (int right = size - 1; right >= 1; right -= 2) {
    if (right == 6)
      right = 5;
    for (int vert = 0; vert < size; ++vert) {
      for (int j = 0; j < 2; ++j) {
        const int x = right - j;
        const bool upward = ((right + 1) & 2) == 0;
        const int y = upward ? size - 1 - vert : vert;
        if (funcMark.func[y][x])
          continue;
        bool dark = modules[y][x];
        if (maskBit(bestMask, x, y))
          dark = !dark;
        current = (current << 1) | (dark ? 1 : 0);
        if (++bitCount == 8) {
          codewords.push_back(static_cast<uint8_t>(current));
          current = 0;
          bitCount = 0;
        }
      }
    }
  }
  // 去交织 + RS 纠错
  struct BlockInfo { int dataLen, ecLen; };
  QVector<BlockInfo> blocks;
  int totalCodewords = 0;
  for (const auto &g : kEcTable[version - 1][bestEc]) {
    for (int b = 0; b < g.blocks; ++b) {
      blocks.push_back({g.data, g.total - g.data});
      totalCodewords += g.total;
    }
  }
  if (codewords.size() < totalCodewords) {
    if (error)
      *error = QStringLiteral("码字数量不足");
    return false;
  }
  QVector<QVector<uint8_t>> blockData(blocks.size()), blockEc(blocks.size());
  int index = 0;
  int maxData = 0, maxEc = 0;
  for (const auto &b : blocks) {
    maxData = std::max(maxData, b.dataLen);
    maxEc = std::max(maxEc, b.ecLen);
  }
  for (int i = 0; i < maxData; ++i)
    for (int b = 0; b < blocks.size(); ++b)
      if (i < blocks[b].dataLen)
        blockData[b].push_back(codewords[index++]);
  for (int i = 0; i < maxEc; ++i)
    for (int b = 0; b < blocks.size(); ++b)
      if (i < blocks[b].ecLen)
        blockEc[b].push_back(codewords[index++]);
  QVector<uint8_t> data;
  for (int b = 0; b < blocks.size(); ++b) {
    QVector<uint8_t> msg = blockData[b] + blockEc[b];
    if (!rsCorrect(msg, blocks[b].ecLen)) {
      if (error)
        *error = QStringLiteral("二维码损坏超出纠错能力,请换清晰图片");
      return false;
    }
    data += msg.mid(0, blocks[b].dataLen);
  }
  // 解析段
  struct BitReader {
    const QVector<uint8_t> &data;
    int pos = 0;
    int read(int n) {
      int value = 0;
      for (int i = 0; i < n; ++i) {
        if (pos >= data.size() * 8)
          return -1;
        value = (value << 1) |
                ((data[pos / 8] >> (7 - pos % 8)) & 1);
        ++pos;
      }
      return value;
    }
  } reader{data};
  QByteArray result;
  static const char *kAlphanumeric =
      "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";
  while (true) {
    const int mode = reader.read(4);
    if (mode < 0 || mode == 0)
      break;
    if (mode == 7) { // ECI:跳过指示符
      int first = reader.read(8);
      if (first < 0)
        break;
      if ((first & 0x80) != 0) {
        reader.read(8);
        if ((first & 0xC0) == 0xC0)
          reader.read(8);
      }
      continue;
    }
    int countBits = 0;
    if (mode == 1)
      countBits = version >= 27 ? 14 : version >= 10 ? 12 : 10;
    else if (mode == 2)
      countBits = version >= 27 ? 13 : version >= 10 ? 11 : 9;
    else if (mode == 4)
      countBits = version >= 10 ? 16 : 8;
    else if (mode == 8)
      countBits = version >= 27 ? 12 : version >= 10 ? 10 : 8;
    else {
      if (error)
        *error = QStringLiteral("不支持的 QR 段模式 %1").arg(mode);
      return false;
    }
    const int count = reader.read(countBits);
    if (count < 0)
      break;
    if (mode == 4) {
      for (int i = 0; i < count; ++i) {
        const int byte = reader.read(8);
        if (byte < 0)
          break;
        result.push_back(static_cast<char>(byte));
      }
    } else if (mode == 2) {
      int remaining = count;
      while (remaining >= 2) {
        const int pair = reader.read(11);
        if (pair < 0)
          break;
        result.push_back(kAlphanumeric[pair / 45]);
        result.push_back(kAlphanumeric[pair % 45]);
        remaining -= 2;
      }
      if (remaining == 1) {
        const int single = reader.read(6);
        if (single >= 0 && single < 45)
          result.push_back(kAlphanumeric[single]);
      }
    } else if (mode == 1) {
      int remaining = count;
      while (remaining >= 3) {
        const int triple = reader.read(10);
        if (triple < 0)
          break;
        result += QByteArray::number(triple).rightJustified(3, '0');
        remaining -= 3;
      }
      if (remaining == 2) {
        const int pair = reader.read(7);
        if (pair >= 0)
          result += QByteArray::number(pair).rightJustified(2, '0');
      } else if (remaining == 1) {
        const int single = reader.read(4);
        if (single >= 0)
          result += QByteArray::number(single);
      }
    } else { // 汉字模式不支持内容还原
      if (error)
        *error = QStringLiteral("不支持汉字模式二维码");
      return false;
    }
  }
  if (result.isEmpty()) {
    if (error)
      *error = QStringLiteral("二维码内容为空或解析失败");
    return false;
  }
  *text = QString::fromUtf8(result);
  return true;
}

} // namespace

QString decodeBinary(const BinaryImage &img, QString *error) {
  const QVector<FinderCandidate> finders = findFinders(img);
  if (finders.size() < 3) {
    if (error)
      *error = QStringLiteral("图片里没找到二维码定位图案,请确认是配对码截图/照片");
    return {};
  }
  // 枚举三元组:直角顶点为左上,另两点为右上/左下。
  QString lastError;
  const int n = std::min(int(finders.size()), 8);
  for (int i = 0; i < n; ++i) {
    for (int j = 0; j < n; ++j) {
      if (j == i)
        continue;
      for (int k = 0; k < n; ++k) {
        if (k == i || k == j)
          continue;
        const QPointF tl = finders[i].center;
        const QPointF a = finders[j].center;
        const QPointF b = finders[k].center;
        const double dA = dist2(tl, a), dB = dist2(tl, b), dAB = dist2(a, b);
        // 直角等腰:两直角边近等,斜边约两倍
        if (dA < 100 || dB < 100)
          continue;
        const double ratio = dA / dB;
        if (ratio < 0.6 || ratio > 1.67)
          continue;
        if (std::abs(dAB - (dA + dB)) > 0.35 * (dA + dB))
          continue;
        // 叉积定方向:a 应为右上,b 为左下(图像坐标 y 向下)
        const double cross =
            (a.x() - tl.x()) * (b.y() - tl.y()) -
            (a.y() - tl.y()) * (b.x() - tl.x());
        QPointF tr = a, bl = b;
        if (cross < 0)
          std::swap(tr, bl);
        const double moduleSize =
            (finders[i].moduleSize + finders[j].moduleSize +
             finders[k].moduleSize) /
            3.0;
        if (moduleSize <= 0)
          continue;
        const double dimension =
            std::sqrt((dA + dB) / 2.0) / moduleSize + 7;
        int version = static_cast<int>(std::round((dimension - 17) / 4.0));
        // 版本估计可能差一,邻近版本都试。
        for (int dv = -1; dv <= 1; ++dv) {
          const int v = version + dv;
          if (v < 1 || v > 15)
            continue;
          const int size = v * 4 + 17;
          // 第四角(右下)由平行四边形近似;透视强时靠 RS 纠错兜底。
          const QPointF br = tr + bl - tl;
          const QPointF src[4] = {QPointF(3.5, 3.5),
                                  QPointF(size - 3.5, 3.5),
                                  QPointF(size - 3.5, size - 3.5),
                                  QPointF(3.5, size - 3.5)};
          const QPointF dst[4] = {tl, tr, br, bl};
          const Homography homo = solveHomography(src, dst);
          if (!homo.valid)
            continue;
          QVector<QVector<bool>> modules(size, QVector<bool>(size, false));
          for (int y = 0; y < size; ++y) {
            for (int x = 0; x < size; ++x) {
              const QPointF p = homo.map(x + 0.5, y + 0.5);
              modules[y][x] = img.at(static_cast<int>(std::round(p.x())),
                                     static_cast<int>(std::round(p.y())));
            }
          }
          QString text, err;
          if (decodeMatrix(modules, &text, &err))
            return text;
          lastError = err;
          // 镜像尝试(前置摄像头照片可能左右翻转)
          QVector<QVector<bool>> mirrored(size, QVector<bool>(size, false));
          for (int y = 0; y < size; ++y)
            for (int x = 0; x < size; ++x)
              mirrored[y][x] = modules[x][y];
          if (decodeMatrix(mirrored, &text, &err))
            return text;
        }
      }
    }
  }
  if (error)
    *error = lastError.isEmpty()
                 ? QStringLiteral("二维码识别失败,请换清晰图片或粘贴引导码")
                 : lastError;
  return {};
}


namespace qr {

QString decodeImage(const QImage &image, QString *error) {
  if (image.isNull() || image.width() < 21 || image.height() < 21) {
    if (error)
      *error = QStringLiteral("图片太小或无效,无法识别二维码");
    return {};
  }
  QImage scaled = image;
  if (std::max(image.width(), image.height()) > 1600) {
    scaled = image.scaled(1600, 1600, Qt::KeepAspectRatio,
                          Qt::SmoothTransformation);
  }
  // 全局阈值(截图)与自适应阈值(照片光照不均)各试一次。
  QString err;
  QString text = decodeBinary(binarizeOtsu(scaled), &err);
  if (!text.isEmpty())
    return text;
  text = decodeBinary(binarize(scaled), &err);
  if (!text.isEmpty())
    return text;
  if (error)
    *error = err;
  return {};
}

} // namespace qr
