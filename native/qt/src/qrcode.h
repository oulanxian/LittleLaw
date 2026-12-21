#pragma once
// QR 编解码(自研,无第三方库):桌面壳不能假设系统装了
// zxing/zbar(Windows 包与 Linux CI 都没有),而扫码配对需要
// 「我的二维码」生成 + 图片/摄像头帧解码,故在此实现子集:
// - 编码:字节模式、纠错级 M、版本 1-15(分片帧最大约
//   285 字节,V12-M 容量 287,余量足够;超限明确报错)。
// - 解码:版本 1-15、四种纠错级、字节/字母数字/数字段,
//   含透视变换采样与 Reed-Solomon 纠错;面向截图与清晰
//   照片,不承诺低光/大角度/遮挡场景(失败如实报错,
//   界面有粘贴引导码兜底)。
// 纠错块表为 QR 规范(ISO/IEC 18004)数据表。
#include <QImage>
#include <QString>
#include <QVector>

namespace qr {

// 文本 -> 模块矩阵(true=黑),不含静区;失败返回空并填 error。
QVector<QVector<bool>> encodeMatrix(const QString &text, QString *error);
// 文本 -> QR 图片(白底黑码,含 2 模块静区,边长约 sizePx)。
QImage encodeImage(const QString &text, int sizePx, QString *error);
// 图片 -> 文本;解不出返回空串并填 error(具体原因)。
QString decodeImage(const QImage &image, QString *error);

} // namespace qr
