#pragma once
// 普通线性图标:QPainter 自绘,无背景、不跟皮肤变色(颜色由调用方给中性色)。
#include <QPainter>
#include <QPainterPath>
#include <QWidget>
#include <cmath>

enum class Icon {
  Workbench, Device, Message, File, Assist, Settings,
  Scan, Upload, Clipboard, Shield, Phone, Search, Plus,
  Check, Clock, Link, Send, Lock, ChevronRight, Monitor,
  Image, Mic, Bell, Archive, Key, Refresh,
  Video, Close, Hangup,
};

inline void drawIcon(QPainter &p, const QRectF &r, Icon icon,
                     const QColor &color, qreal width = 1.7) {
  p.save();
  p.setRenderHint(QPainter::Antialiasing);
  QPen pen(color, width, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin);
  p.setPen(pen);
  p.setBrush(Qt::NoBrush);
  const qreal x = r.x(), y = r.y(), w = r.width(), h = r.height();
  auto pt = [&](qreal fx, qreal fy) { return QPointF(x + fx * w, y + fy * h); };
  switch (icon) {
  case Icon::Workbench: // 四宫格
    for (int i = 0; i < 2; ++i)
      for (int j = 0; j < 2; ++j)
        p.drawRoundedRect(QRectF(pt(0.08 + i * 0.48, 0.08 + j * 0.48),
                                 QSizeF(w * 0.36, h * 0.36)),
                          w * 0.09, w * 0.09);
    break;
  case Icon::Device: { // 显示器 + 手机
    p.drawRoundedRect(QRectF(pt(0.04, 0.14), QSizeF(w * 0.62, h * 0.52)),
                      w * 0.07, w * 0.07);
    p.drawLine(pt(0.35, 0.66), pt(0.35, 0.84));
    p.drawLine(pt(0.18, 0.86), pt(0.52, 0.86));
    p.drawRoundedRect(QRectF(pt(0.70, 0.34), QSizeF(w * 0.26, h * 0.52)),
                      w * 0.07, w * 0.07);
    break;
  }
  case Icon::Message: { // 气泡
    QPainterPath path;
    path.addRoundedRect(QRectF(pt(0.06, 0.10), QSizeF(w * 0.88, h * 0.62)),
                        w * 0.16, w * 0.16);
    p.drawPath(path);
    p.drawLine(pt(0.26, 0.72), pt(0.24, 0.90));
    p.drawLine(pt(0.24, 0.90), pt(0.48, 0.72));
    break;
  }
  case Icon::File: { // 文件夹
    QPainterPath path;
    path.moveTo(pt(0.06, 0.84));
    path.lineTo(pt(0.06, 0.24));
    path.lineTo(pt(0.38, 0.24));
    path.lineTo(pt(0.50, 0.38));
    path.lineTo(pt(0.94, 0.38));
    path.lineTo(pt(0.94, 0.84));
    path.closeSubpath();
    p.drawPath(path);
    break;
  }
  case Icon::Assist: { // 屏幕 + 光标
    p.drawRoundedRect(QRectF(pt(0.05, 0.10), QSizeF(w * 0.78, h * 0.58)),
                      w * 0.07, w * 0.07);
    p.drawLine(pt(0.44, 0.68), pt(0.44, 0.84));
    p.drawLine(pt(0.26, 0.86), pt(0.62, 0.86));
    QPainterPath cur;
    cur.moveTo(pt(0.60, 0.52));
    cur.lineTo(pt(0.60, 0.90));
    cur.lineTo(pt(0.72, 0.78));
    cur.lineTo(pt(0.80, 0.96));
    cur.lineTo(pt(0.90, 0.91));
    cur.lineTo(pt(0.82, 0.74));
    cur.lineTo(pt(0.96, 0.74));
    cur.closeSubpath();
    p.setBrush(color);
    p.drawPath(cur);
    break;
  }
  case Icon::Settings: { // 齿轮:圆 + 八辐
    const QPointF c = pt(0.5, 0.5);
    p.drawEllipse(c, w * 0.17, h * 0.17);
    for (int i = 0; i < 8; ++i) {
      const double a = i * M_PI / 4.0;
      p.drawLine(c + QPointF(std::cos(a) * w * 0.27, std::sin(a) * h * 0.27),
                 c + QPointF(std::cos(a) * w * 0.40, std::sin(a) * h * 0.40));
    }
    break;
  }
  case Icon::Scan: { // 四角 + 横线
    const qreal L = 0.26;
    p.drawLine(pt(0.08, 0.08 + L), pt(0.08, 0.08));
    p.drawLine(pt(0.08, 0.08), pt(0.08 + L, 0.08));
    p.drawLine(pt(0.92 - L, 0.08), pt(0.92, 0.08));
    p.drawLine(pt(0.92, 0.08), pt(0.92, 0.08 + L));
    p.drawLine(pt(0.92, 0.92 - L), pt(0.92, 0.92));
    p.drawLine(pt(0.92, 0.92), pt(0.92 - L, 0.92));
    p.drawLine(pt(0.08 + L, 0.92), pt(0.08, 0.92));
    p.drawLine(pt(0.08, 0.92), pt(0.08, 0.92 - L));
    p.drawLine(pt(0.24, 0.5), pt(0.76, 0.5));
    break;
  }
  case Icon::Upload:
    p.drawLine(pt(0.5, 0.78), pt(0.5, 0.16));
    p.drawLine(pt(0.30, 0.36), pt(0.5, 0.14));
    p.drawLine(pt(0.70, 0.36), pt(0.5, 0.14));
    p.drawLine(pt(0.14, 0.72), pt(0.14, 0.88));
    p.drawLine(pt(0.14, 0.88), pt(0.86, 0.88));
    p.drawLine(pt(0.86, 0.88), pt(0.86, 0.72));
    break;
  case Icon::Clipboard:
    p.drawRoundedRect(QRectF(pt(0.20, 0.10), QSizeF(w * 0.60, h * 0.82)),
                      w * 0.08, w * 0.08);
    p.drawRoundedRect(QRectF(pt(0.36, 0.04), QSizeF(w * 0.28, h * 0.16)),
                      w * 0.06, w * 0.06);
    p.drawLine(pt(0.34, 0.44), pt(0.66, 0.44));
    p.drawLine(pt(0.34, 0.62), pt(0.58, 0.62));
    break;
  case Icon::Shield: {
    QPainterPath path;
    path.moveTo(pt(0.5, 0.06));
    path.lineTo(pt(0.84, 0.18));
    path.lineTo(pt(0.84, 0.48));
    path.cubicTo(pt(0.84, 0.74), pt(0.68, 0.88), pt(0.5, 0.95));
    path.cubicTo(pt(0.32, 0.88), pt(0.16, 0.74), pt(0.16, 0.48));
    path.lineTo(pt(0.16, 0.18));
    path.closeSubpath();
    p.drawPath(path);
    p.drawLine(pt(0.36, 0.50), pt(0.47, 0.61));
    p.drawLine(pt(0.47, 0.61), pt(0.66, 0.38));
    break;
  }
  case Icon::Phone: {
    QPainterPath path;
    path.moveTo(pt(0.28, 0.10));
    path.cubicTo(pt(0.14, 0.16), pt(0.10, 0.30), pt(0.16, 0.46));
    path.cubicTo(pt(0.26, 0.72), pt(0.46, 0.88), pt(0.68, 0.92));
    path.cubicTo(pt(0.82, 0.94), pt(0.90, 0.86), pt(0.90, 0.76));
    path.lineTo(pt(0.90, 0.64));
    path.lineTo(pt(0.66, 0.56));
    path.lineTo(pt(0.56, 0.68));
    path.cubicTo(pt(0.44, 0.60), pt(0.34, 0.48), pt(0.29, 0.34));
    path.lineTo(pt(0.42, 0.26));
    path.lineTo(pt(0.38, 0.10));
    path.closeSubpath();
    p.drawPath(path);
    break;
  }
  case Icon::Search:
    p.drawEllipse(pt(0.44, 0.44), w * 0.30, h * 0.30);
    p.drawLine(pt(0.66, 0.66), pt(0.90, 0.90));
    break;
  case Icon::Plus:
    p.drawLine(pt(0.5, 0.16), pt(0.5, 0.84));
    p.drawLine(pt(0.16, 0.5), pt(0.84, 0.5));
    break;
  case Icon::Check:
    p.drawLine(pt(0.16, 0.54), pt(0.40, 0.78));
    p.drawLine(pt(0.40, 0.78), pt(0.86, 0.24));
    break;
  case Icon::Clock:
    p.drawEllipse(pt(0.5, 0.5), w * 0.40, h * 0.40);
    p.drawLine(pt(0.5, 0.5), pt(0.5, 0.28));
    p.drawLine(pt(0.5, 0.5), pt(0.68, 0.60));
    break;
  case Icon::Link:
    p.drawLine(pt(0.42, 0.58), pt(0.58, 0.42));
    p.drawArc(QRectF(pt(0.10, 0.38), QSizeF(w * 0.44, h * 0.44)), 90 * 16,
              200 * 16);
    p.drawArc(QRectF(pt(0.46, 0.18), QSizeF(w * 0.44, h * 0.44)), 270 * 16,
              200 * 16);
    break;
  case Icon::Send: {
    QPainterPath path;
    path.moveTo(pt(0.08, 0.50));
    path.lineTo(pt(0.92, 0.10));
    path.lineTo(pt(0.62, 0.92));
    path.lineTo(pt(0.46, 0.62));
    path.closeSubpath();
    p.drawPath(path);
    p.drawLine(pt(0.46, 0.62), pt(0.92, 0.10));
    break;
  }
  case Icon::Lock:
    p.drawRoundedRect(QRectF(pt(0.18, 0.42), QSizeF(w * 0.64, h * 0.48)),
                      w * 0.08, w * 0.08);
    p.drawArc(QRectF(pt(0.30, 0.10), QSizeF(w * 0.40, h * 0.44)), 0, 180 * 16);
    p.setBrush(color);
    p.drawEllipse(pt(0.5, 0.64), w * 0.055, h * 0.055);
    break;
  case Icon::ChevronRight:
    p.drawLine(pt(0.36, 0.18), pt(0.68, 0.5));
    p.drawLine(pt(0.68, 0.5), pt(0.36, 0.82));
    break;
  case Icon::Monitor:
    p.drawRoundedRect(QRectF(pt(0.06, 0.12), QSizeF(w * 0.88, h * 0.60)),
                      w * 0.07, w * 0.07);
    p.drawLine(pt(0.5, 0.72), pt(0.5, 0.86));
    p.drawLine(pt(0.30, 0.88), pt(0.70, 0.88));
    break;
  case Icon::Image:
    p.drawRoundedRect(QRectF(pt(0.08, 0.14), QSizeF(w * 0.84, h * 0.72)),
                      w * 0.08, w * 0.08);
    p.drawEllipse(pt(0.32, 0.36), w * 0.08, h * 0.08);
    p.drawLine(pt(0.08, 0.76), pt(0.40, 0.48));
    p.drawLine(pt(0.40, 0.48), pt(0.60, 0.64));
    p.drawLine(pt(0.60, 0.64), pt(0.78, 0.52));
    p.drawLine(pt(0.78, 0.52), pt(0.92, 0.64));
    break;
  case Icon::Mic:
    p.drawRoundedRect(QRectF(pt(0.38, 0.06), QSizeF(w * 0.24, h * 0.52)),
                      w * 0.12, w * 0.12);
    p.drawArc(QRectF(pt(0.22, 0.26), QSizeF(w * 0.56, h * 0.52)), 180 * 16,
              180 * 16);
    p.drawLine(pt(0.5, 0.78), pt(0.5, 0.92));
    break;
  case Icon::Bell:
    p.drawArc(QRectF(pt(0.24, 0.10), QSizeF(w * 0.52, h * 0.62)), 0, 180 * 16);
    p.drawLine(pt(0.24, 0.41), pt(0.18, 0.74));
    p.drawLine(pt(0.76, 0.41), pt(0.82, 0.74));
    p.drawLine(pt(0.18, 0.74), pt(0.82, 0.74));
    p.drawArc(QRectF(pt(0.40, 0.72), QSizeF(w * 0.20, h * 0.18)), 180 * 16,
              180 * 16);
    break;
  case Icon::Archive:
    p.drawRoundedRect(QRectF(pt(0.08, 0.14), QSizeF(w * 0.84, h * 0.22)),
                      w * 0.05, w * 0.05);
    p.drawLine(pt(0.16, 0.36), pt(0.16, 0.88));
    p.drawLine(pt(0.84, 0.36), pt(0.84, 0.88));
    p.drawLine(pt(0.16, 0.88), pt(0.84, 0.88));
    p.drawLine(pt(0.38, 0.56), pt(0.62, 0.56));
    break;
  case Icon::Key:
    p.drawEllipse(pt(0.34, 0.34), w * 0.24, h * 0.24);
    p.drawLine(pt(0.52, 0.52), pt(0.90, 0.90));
    p.drawLine(pt(0.74, 0.74), pt(0.88, 0.60));
    p.drawLine(pt(0.84, 0.84), pt(0.96, 0.72));
    break;
  case Icon::Refresh:
    p.drawArc(QRectF(pt(0.14, 0.14), QSizeF(w * 0.72, h * 0.72)), 40 * 16,
              290 * 16);
    p.drawLine(pt(0.86, 0.10), pt(0.86, 0.34));
    p.drawLine(pt(0.86, 0.34), pt(0.62, 0.32));
    break;
  case Icon::Video: { // 摄像机:机身 + 镜头
    p.drawRoundedRect(QRectF(pt(0.05, 0.26), QSizeF(w * 0.58, h * 0.48)),
                      w * 0.09, w * 0.09);
    QPainterPath lens;
    lens.moveTo(pt(0.63, 0.42));
    lens.lineTo(pt(0.94, 0.26));
    lens.lineTo(pt(0.94, 0.74));
    lens.lineTo(pt(0.63, 0.58));
    lens.closeSubpath();
    p.drawPath(lens);
    break;
  }
  case Icon::Close:
    p.drawLine(pt(0.22, 0.22), pt(0.78, 0.78));
    p.drawLine(pt(0.78, 0.22), pt(0.22, 0.78));
    break;
  case Icon::Hangup: { // 电话听筒转 135°:iOS 挂断式
    p.translate(pt(0.5, 0.5));
    p.rotate(135);
    p.translate(-pt(0.5, 0.5));
    QPainterPath path;
    path.moveTo(pt(0.28, 0.10));
    path.cubicTo(pt(0.14, 0.16), pt(0.10, 0.30), pt(0.16, 0.46));
    path.cubicTo(pt(0.26, 0.72), pt(0.46, 0.88), pt(0.68, 0.92));
    path.cubicTo(pt(0.82, 0.94), pt(0.90, 0.86), pt(0.90, 0.76));
    path.lineTo(pt(0.90, 0.64));
    path.lineTo(pt(0.66, 0.56));
    path.lineTo(pt(0.56, 0.68));
    path.cubicTo(pt(0.44, 0.60), pt(0.34, 0.48), pt(0.29, 0.34));
    path.lineTo(pt(0.42, 0.26));
    path.lineTo(pt(0.38, 0.10));
    path.closeSubpath();
    p.drawPath(path);
    break;
  }
  }
  p.restore();
}

class IconWidget : public QWidget {
public:
  IconWidget(Icon icon, int size = 20, QColor color = QColor("#43554f"),
             QWidget *parent = nullptr)
      : QWidget(parent), icon_(icon), color_(color) {
    setFixedSize(size, size);
    setAttribute(Qt::WA_TransparentForMouseEvents);
  }
  void setColor(const QColor &c) { color_ = c; update(); }

protected:
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    drawIcon(p, QRectF(1.5, 1.5, width() - 3, height() - 3), icon_,
               color_, 1.6);
  }

private:
  Icon icon_;
  QColor color_;
};

// 3x 渲染 + DPR 标注:Windows 125%/150% 缩放下线性图标不糊。
inline QIcon makeIcon(Icon icon, const QColor &color, int size = 20) {
  QPixmap pm(size * 3, size * 3);
  pm.fill(Qt::transparent);
  pm.setDevicePixelRatio(3.0);
  QPainter p(&pm);
  // 画笔坐标是逻辑像素(DPR 已由 pixmap 承担),不要再乘 3。
  drawIcon(p, QRectF(1, 1, size - 2, size - 2), icon, color, 1.6);
  return QIcon(pm);
}
