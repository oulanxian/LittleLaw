#pragma once
// 审美定版:皮肤只染背景氛围(淡淡晕染),卡片/文字保持素净;
// 图标普通线性、无背景、不跟皮肤变色;无高饱和渐变。
#include <QColor>
#include <QString>

struct Skin {
  QString name;
  QColor base;   // 背景底色
  QColor washA;  // 晕染 1(左上)
  QColor washB;  // 晕染 2(右下)
  QColor washC;  // 晕染 3(中右,极淡暖/冷点缀)
  QColor accent; // 仅用于选中文字/我方气泡氛围/开关,不染图标底
  QColor bubble; // 我方气泡
};

inline const Skin kSkins[] = {
    // 薄荷汽水(默认)
    {QStringLiteral("薄荷汽水"), QColor("#f4f9f6"), QColor("#cdeee0"),
     QColor("#d9f0ea"), QColor("#eef3d8"), QColor("#14705f"),
     QColor("#d8f0e4")},
    // 雾蓝
    {QStringLiteral("雾蓝"), QColor("#f3f7fa"), QColor("#d3e6f2"),
     QColor("#ddebf3"), QColor("#e8e2f2"), QColor("#2f5f7a"),
     QColor("#dbeaf3")},
    // 暖杏
    {QStringLiteral("暖杏"), QColor("#faf7f2"), QColor("#f3e3cb"),
     QColor("#f6ead9"), QColor("#e2efe0"), QColor("#8a5a2b"),
     QColor("#f6e8d2")},
    // 素白
    {QStringLiteral("素白"), QColor("#f7f8f7"), QColor("#e8ecea"),
     QColor("#eef0ee"), QColor("#eef0ee"), QColor("#3f5a52"),
     QColor("#e4ede8")},
};
inline constexpr int kSkinCount = 4;

namespace pal {
inline const QColor kText("#1d2b27");
inline const QColor kMuted("#6d7f79");
inline const QColor kFaint("#9db0a9");
inline const QColor kBorder("#e1eae5");
inline const QColor kCard(255, 255, 255, 205);
inline const QColor kOnline("#2e9e6b");
inline const QColor kWarn("#c07a2c");
inline const QColor kDanger("#b34a42");
} // namespace pal

inline QString appStyleSheet(const Skin &skin) {
  return QStringLiteral(R"(
QWidget { color: #1d2b27; font-size: 13px; }
QLabel { background: transparent; }
QFrame#card {
  background: rgba(255,255,255,0.80);
  border: 1px solid #e1eae5; border-radius: 16px;
}
QFrame#panel {
  background: rgba(255,255,255,0.55);
  border: none; border-right: 1px solid #e1eae5;
}
QFrame#row { background: transparent; border: 1px solid transparent; border-radius: 12px; }
QFrame#row:hover { background: rgba(255,255,255,0.65); }
QFrame#row[selected="true"] {
  background: rgba(255,255,255,0.92); border: 1px solid #e1eae5;
}
QFrame#tile {
  background: rgba(255,255,255,0.65);
  border: 1px solid #e1eae5; border-radius: 14px;
}
QFrame#tile:hover { background: rgba(255,255,255,0.95); }
QPushButton#nav {
  background: transparent; border: none; border-radius: 12px;
  padding: 9px 12px; text-align: left; font-size: 14px; color: #43554f;
}
QPushButton#nav:hover { background: rgba(255,255,255,0.55); }
QPushButton#nav:checked {
  background: rgba(255,255,255,0.92); color: %1; font-weight: 600;
}
QPushButton#ghost {
  background: rgba(255,255,255,0.70); border: 1px solid #dbe6e0;
  border-radius: 10px; padding: 6px 14px; color: #2c3f39;
}
QPushButton#ghost:hover { background: #ffffff; }
QPushButton#primary {
  background: %1; border: none; border-radius: 10px;
  padding: 7px 16px; color: #ffffff; font-weight: 600;
}
QPushButton#primary:hover { background: %1; }
QPushButton#primary:disabled { background: #c3d2ca; color: #f2f6f3; }
QPushButton#ghost:disabled { color: #9db0a7; }
QLineEdit:disabled { color: #9db0a7; }
QPushButton#textBtn {
  background: transparent; border: none; padding: 4px 6px; color: %1;
}
QLineEdit {
  background: rgba(255,255,255,0.85); border: 1px solid #dbe6e0;
  border-radius: 10px; padding: 7px 12px; selection-background-color: %2;
}
QLineEdit:focus { border-color: %1; }
QProgressBar {
  background: #e6eee9; border: none; border-radius: 3px; height: 6px;
  text-align: center; color: transparent;
}
QProgressBar::chunk { background: %1; border-radius: 3px; }
QScrollArea { background: transparent; border: none; }
QScrollBar:vertical { background: transparent; width: 8px; margin: 2px; }
QScrollBar::handle:vertical {
  background: rgba(120,140,132,0.35); border-radius: 4px; min-height: 36px;
}
QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical { height: 0; }
QStatusBar { background: rgba(255,255,255,0.45); border-top: 1px solid #e1eae5; }
QStatusBar::item { border: none; }
)")
      .arg(skin.accent.name(), skin.bubble.name());
}
