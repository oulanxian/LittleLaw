#pragma once
#include <QFrame>
#include <QGraphicsDropShadowEffect>
#include <QHBoxLayout>
#include <QLabel>
#include <QLinearGradient>
#include <QPainter>
#include <QRadialGradient>
#include <QVariantAnimation>
#include <QVBoxLayout>

#include "icons.h"
#include "theme.h"

// 柔影:玻璃/卡片的层次靠它,不靠深色描边(iOS 材质观感)。
// 只给卡片级容器,行/磁贴不加,免列表重绘拖慢。
inline void softShadow(QWidget *w, int blur = 26, int alpha = 30,
                       int dy = 5) {
  auto *shadow = new QGraphicsDropShadowEffect(w);
  shadow->setBlurRadius(blur);
  shadow->setOffset(0, dy);
  shadow->setColor(QColor(29, 43, 39, alpha));
  w->setGraphicsEffect(shadow);
}

// 背景氛围:底色 + 顶部淡淡晕染(iOS ambientBackground 的
// top→center 渐变)+ 两团极淡侧晕,皮肤只染这里(与个人卡/
// 我方气泡)。浓度压低,避免满屏花哨。
class WashBackground : public QWidget {
public:
  explicit WashBackground(QWidget *parent = nullptr) : QWidget(parent) {}
  void setSkin(const Skin &skin) { skin_ = skin; update(); }
  const Skin &skin() const { return skin_; }

protected:
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    p.fillRect(rect(), skin_.base);
    // 顶部氛围渐变:上浓下淡,到中部消失。
    QLinearGradient top(0, 0, 0, height() * 0.55);
    QColor washTop = skin_.washA;
    washTop.setAlpha(88);
    QColor washClear = skin_.washA;
    washClear.setAlpha(0);
    top.setColorAt(0, washTop);
    top.setColorAt(1, washClear);
    p.fillRect(rect(), top);
    auto blob = [&](qreal fx, qreal fy, qreal fr, const QColor &c,
                    int alpha) {
      const QPointF center(width() * fx, height() * fy);
      const qreal radius = qMax(width(), height()) * fr;
      QRadialGradient g(center, radius);
      QColor inner = c;
      inner.setAlpha(alpha);
      QColor outer = c;
      outer.setAlpha(0);
      g.setColorAt(0, inner);
      g.setColorAt(1, outer);
      p.fillRect(rect(), g);
    };
    blob(1.02, 1.05, 0.60, skin_.washB, 72);
    blob(0.82, 0.10, 0.36, skin_.washC, 52);
  }

private:
  Skin skin_ = kSkins[0];
};

// 头像:素净淡底(微渐变)+ 首字 + 发丝描边,无彩色图标底。
class Avatar : public QWidget {
public:
  Avatar(const QString &name, int size = 40, QWidget *parent = nullptr)
      : QWidget(parent), name_(name) {
    setFixedSize(size, size);
  }

protected:
  void paintEvent(QPaintEvent *) override {
    static const QColor tints[] = {QColor("#dcebe2"), QColor("#dde7ee"),
                                   QColor("#eee5d8"), QColor("#e6e2ee"),
                                   QColor("#e9e4da")};
    uint hash = 0;
    for (QChar c : name_)
      hash = hash * 31 + c.unicode();
    const QColor tint = tints[hash % 5];
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    QLinearGradient g(0, 0, 0, height());
    g.setColorAt(0, tint.lighter(106));
    g.setColorAt(1, tint.darker(103));
    p.setPen(QPen(QColor(29, 43, 39, 22), 1));
    p.setBrush(g);
    p.drawEllipse(rect().adjusted(0, 0, -1, -1));
    p.setPen(QColor("#43554f"));
    QFont f = font();
    f.setPixelSize(height() * 2 / 5);
    f.setWeight(QFont::DemiBold);
    p.setFont(f);
    p.drawText(rect(), Qt::AlignCenter, name_.left(1));
  }

private:
  QString name_;
};

// 开关:iOS 尺寸与动效(44×26、滑块带影、180ms 缓动);
// 开启色是状态绿,不跟皮肤变色。
class ToggleSwitch : public QWidget {
  Q_OBJECT
public:
  explicit ToggleSwitch(bool on = false, QWidget *parent = nullptr)
      : QWidget(parent), on_(on), pos_(on ? 1.0 : 0.0) {
    setFixedSize(44, 26);
    setCursor(Qt::PointingHandCursor);
    anim_ = new QVariantAnimation(this);
    anim_->setDuration(180);
    anim_->setEasingCurve(QEasingCurve::OutCubic);
    connect(anim_, &QVariantAnimation::valueChanged, this,
            [this](const QVariant &v) {
              pos_ = v.toReal();
              update();
            });
  }
  bool isOn() const { return on_; }
  // 兼容旧调用:开启色固定状态绿,皮肤不染开关。
  void setAccent(const QColor &) { update(); }
signals:
  void toggled(bool on);

protected:
  void mousePressEvent(QMouseEvent *) override {
    on_ = !on_;
    anim_->stop();
    anim_->setStartValue(pos_);
    anim_->setEndValue(on_ ? 1.0 : 0.0);
    anim_->start();
    emit toggled(on_);
  }
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setPen(Qt::NoPen);
    // 轨道色随 pos_ 在灰绿与状态绿间插值,滑动不跳变。
    const QColor off("#cfdbd5");
    const QColor on = pal::kOnline;
    const QColor track(
        int(off.red() + (on.red() - off.red()) * pos_),
        int(off.green() + (on.green() - off.green()) * pos_),
        int(off.blue() + (on.blue() - off.blue()) * pos_));
    p.setBrush(track);
    p.drawRoundedRect(rect(), height() / 2.0, height() / 2.0);
    const qreal d = height() - 4;
    const qreal x = 2 + (width() - d - 4) * pos_;
    p.setBrush(QColor(29, 43, 39, 45));
    p.drawEllipse(QRectF(x, 3, d, d)); // 滑块投影
    p.setBrush(Qt::white);
    p.drawEllipse(QRectF(x, 2, d, d));
  }

private:
  bool on_;
  qreal pos_;
  QVariantAnimation *anim_ = nullptr;
};

class ClickableFrame : public QFrame {
  Q_OBJECT
public:
  explicit ClickableFrame(QWidget *parent = nullptr) : QFrame(parent) {
    setCursor(Qt::PointingHandCursor);
  }
signals:
  void clicked();

protected:
  void mouseReleaseEvent(QMouseEvent *) override { emit clicked(); }
};

// ---- 小工具 ----
inline QLabel *label(const QString &text, int px = 13,
                     QFont::Weight weight = QFont::Normal,
                     const QColor &color = pal::kText) {
  auto *l = new QLabel(text);
  QFont f = l->font();
  f.setPixelSize(px);
  f.setWeight(weight);
  l->setFont(f);
  l->setStyleSheet(QStringLiteral("color:%1;").arg(color.name()));
  return l;
}

inline QLabel *muted(const QString &text, int px = 12) {
  return label(text, px, QFont::Normal, pal::kMuted);
}

// 分组标题:iOS section header 式——小一号、次级色、半粗。
inline QLabel *sectionTitle(const QString &text) {
  auto *l = label(text, 13, QFont::DemiBold, QColor("#5a6d66"));
  l->setContentsMargins(2, 2, 0, 0);
  return l;
}

// 状态小签:胶囊淡底小字,不抢眼。
inline QLabel *chip(const QString &text, const QColor &fg,
                    const QColor &bg) {
  auto *l = label(text, 11, QFont::Medium, fg);
  l->setStyleSheet(QStringLiteral(
                       "color:%1;background:%2;border-radius:10px;"
                       "padding:4px 10px;")
                       .arg(fg.name(), bg.name()));
  l->setAlignment(Qt::AlignCenter);
  return l;
}

inline QWidget *dot(const QColor &color, int size = 8) {
  auto *w = new QWidget;
  w->setFixedSize(size, size);
  w->setStyleSheet(QStringLiteral("background:%1;border-radius:%2px;")
                       .arg(color.name())
                       .arg(size / 2));
  return w;
}

inline QFrame *card(QWidget *parent = nullptr) {
  auto *f = new QFrame(parent);
  f->setObjectName(QStringLiteral("card"));
  softShadow(f);
  return f;
}

// 玻璃容器(工具栏/浮层):半透明白 + 高光描边 + 柔影。
inline QFrame *glassCard(QWidget *parent = nullptr) {
  auto *f = new QFrame(parent);
  f->setObjectName(QStringLiteral("glass"));
  softShadow(f, 30, 34, 6);
  return f;
}

inline QVBoxLayout *vbox(QWidget *w, int margin = 16, int spacing = 10) {
  auto *l = new QVBoxLayout(w);
  l->setContentsMargins(margin, margin, margin, margin);
  l->setSpacing(spacing);
  return l;
}

inline QHBoxLayout *hbox(QWidget *w, int margin = 0, int spacing = 10) {
  auto *l = new QHBoxLayout(w);
  l->setContentsMargins(margin, margin, margin, margin);
  l->setSpacing(spacing);
  return l;
}

inline void clearLayout(QLayout *layout) {
  while (QLayoutItem *item = layout->takeAt(0)) {
    if (QWidget *w = item->widget())
      w->deleteLater();
    if (QLayout *sub = item->layout())
      clearLayout(sub);
    delete item;
  }
}
