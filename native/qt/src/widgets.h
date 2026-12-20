#pragma once
#include <QFrame>
#include <QHBoxLayout>
#include <QLabel>
#include <QPainter>
#include <QRadialGradient>
#include <QVBoxLayout>

#include "icons.h"
#include "theme.h"

// 背景氛围:底色 + 三团极淡晕染,皮肤只染这里(与我方气泡)。
class WashBackground : public QWidget {
public:
  explicit WashBackground(QWidget *parent = nullptr) : QWidget(parent) {}
  void setSkin(const Skin &skin) { skin_ = skin; update(); }
  const Skin &skin() const { return skin_; }

protected:
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    p.fillRect(rect(), skin_.base);
    auto blob = [&](qreal fx, qreal fy, qreal fr, const QColor &c) {
      const QPointF center(width() * fx, height() * fy);
      const qreal radius = qMax(width(), height()) * fr;
      QRadialGradient g(center, radius);
      QColor inner = c;
      inner.setAlpha(150);
      QColor outer = c;
      outer.setAlpha(0);
      g.setColorAt(0, inner);
      g.setColorAt(1, outer);
      p.fillRect(rect(), g);
    };
    blob(0.06, -0.05, 0.55, skin_.washA);
    blob(1.02, 1.05, 0.60, skin_.washB);
    blob(0.78, 0.12, 0.38, skin_.washC);
  }

private:
  Skin skin_ = kSkins[0];
};

// 头像:素净淡底 + 首字,无彩色图标底。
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
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setPen(Qt::NoPen);
    p.setBrush(tints[hash % 5]);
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

class ToggleSwitch : public QWidget {
  Q_OBJECT
public:
  explicit ToggleSwitch(bool on = false, QWidget *parent = nullptr)
      : QWidget(parent), on_(on) {
    setFixedSize(40, 23);
    setCursor(Qt::PointingHandCursor);
  }
  bool isOn() const { return on_; }
  void setAccent(const QColor &c) { accent_ = c; update(); }
signals:
  void toggled(bool on);

protected:
  void mousePressEvent(QMouseEvent *) override {
    on_ = !on_;
    update();
    emit toggled(on_);
  }
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setPen(Qt::NoPen);
    p.setBrush(on_ ? accent_ : QColor("#cfdbd5"));
    p.drawRoundedRect(rect(), height() / 2.0, height() / 2.0);
    p.setBrush(Qt::white);
    const qreal d = height() - 6;
    p.drawEllipse(QRectF(on_ ? width() - d - 3 : 3, 3, d, d));
  }

private:
  bool on_;
  QColor accent_ = kSkins[0].accent;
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

inline QLabel *sectionTitle(const QString &text) {
  auto *l = label(text, 13, QFont::DemiBold, QColor("#43554f"));
  l->setContentsMargins(2, 0, 0, 0);
  return l;
}

// 状态小签:淡底小字,不抢眼。
inline QLabel *chip(const QString &text, const QColor &fg,
                    const QColor &bg) {
  auto *l = label(text, 11, QFont::Medium, fg);
  l->setStyleSheet(QStringLiteral(
                       "color:%1;background:%2;border-radius:8px;"
                       "padding:2px 8px;")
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
