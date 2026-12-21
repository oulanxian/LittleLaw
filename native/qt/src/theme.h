#pragma once
// 审美定版(与 iOS Theme.swift 对齐):皮肤只染氛围——背景晕染、
// 个人卡、我方气泡;图标普通线性、无背景、不跟皮肤变色;
// 选中底/开关/状态色走中性与状态语义,不染皮肤,避免高饱和塑料感。
// 玻璃感在 Qt Widgets 无系统材质,用半透明白 + 顶部高光描边 +
// 柔影逼近(ultraThinMaterial 的观感),不自绘假折射。
#include <QColor>
#include <QString>

struct Skin {
  QString name;
  QColor base;   // 背景底色
  QColor washA;  // 晕染 1(左上)
  QColor washB;  // 晕染 2(右下)
  QColor washC;  // 晕染 3(中右,极淡暖/冷点缀)
  QColor accent; // 功能强调:主按钮/聚焦环/进度(低饱和深色,非氛围色)
  QColor bubble; // 我方气泡(氛围)
  QColor card;   // 个人卡氛围(氛围,极淡)
};

inline const Skin kSkins[] = {
    // 薄荷汽水(默认)
    {QStringLiteral("薄荷汽水"), QColor("#f4f9f6"), QColor("#cdeee0"),
     QColor("#d9f0ea"), QColor("#eef3d8"), QColor("#14705f"),
     QColor("#d8f0e4"), QColor("#e3f2ea")},
    // 雾蓝(对 iOS 冰蓝:ambient 0.45/0.65/0.90 压低浓度)
    {QStringLiteral("雾蓝"), QColor("#f3f7fa"), QColor("#d3e6f2"),
     QColor("#ddebf3"), QColor("#e8e2f2"), QColor("#2f5f7a"),
     QColor("#dbeaf3"), QColor("#e4eef5")},
    // 暖杏(对 iOS 暖灰:ambient 0.75/0.65/0.55 压低浓度)
    {QStringLiteral("暖杏"), QColor("#faf7f2"), QColor("#f3e3cb"),
     QColor("#f6ead9"), QColor("#e2efe0"), QColor("#8a5a2b"),
     QColor("#f6e8d2"), QColor("#f5ecdd")},
    // 素白(对 iOS 素净:中性灰氛围)
    {QStringLiteral("素白"), QColor("#f7f8f7"), QColor("#e8ecea"),
     QColor("#eef0ee"), QColor("#eef0ee"), QColor("#3f5a52"),
     QColor("#e4ede8"), QColor("#ecefec")},
};
inline constexpr int kSkinCount = 4;

namespace pal {
inline const QColor kText("#1d2b27");
inline const QColor kSecondary("#43554f");
inline const QColor kMuted("#6d7f79");
inline const QColor kFaint("#9db0a9");
inline const QColor kBorder("#e1eae5");
inline const QColor kHairline(29, 43, 39, 26); // rgba(0.10) 分隔线
inline const QColor kCard(255, 255, 255, 214);
inline const QColor kOnline("#2e9e6b");
inline const QColor kWarn("#c07a2c");
inline const QColor kDanger("#b34a42");
inline const QColor kCallGreen("#2f9e63"); // 通话接听/拨打(iOS 绿压低饱和)
inline const QColor kCallRed("#c94f45");   // 挂断/拒绝
} // namespace pal

// %1=accent %2=bubble %3=base %4=accent 深一档(pressed) %5=个人卡氛围
inline QString appStyleSheet(const Skin &skin) {
  const QColor accentPressed = skin.accent.darker(112);
  return QStringLiteral(R"(
QWidget { color: #1d2b27; font-size: 13px; }
QLabel { background: transparent; }
QMainWindow, QDialog, QMessageBox { background: %3; }
QToolTip {
  background: rgba(29,43,39,0.92); color: #ffffff; border: none;
  border-radius: 8px; padding: 5px 10px; font-size: 12px;
}

/* ---- 卡片 / 玻璃 / 面板 ---- */
QFrame#card {
  background: rgba(255,255,255,0.86);
  border: 1px solid rgba(29,43,39,0.07); border-radius: 18px;
}
QFrame#personalCard {
  background: %5;
  border: 1px solid rgba(29,43,39,0.06); border-radius: 16px;
}
QFrame#glass {
  background: rgba(255,255,255,0.66);
  border: 1px solid rgba(29,43,39,0.08); border-radius: 18px;
}
QFrame#toolbar {
  background: rgba(255,255,255,0.55);
  border: none; border-bottom: 1px solid rgba(29,43,39,0.08);
}
QFrame#composer {
  background: rgba(255,255,255,0.78);
  border: 1px solid rgba(29,43,39,0.09); border-radius: 24px;
}
QFrame#sidebar {
  background: rgba(255,255,255,0.42);
  border: none; border-right: 1px solid rgba(29,43,39,0.07);
}
QFrame#panel {
  background: rgba(255,255,255,0.50);
  border: none; border-right: 1px solid rgba(29,43,39,0.07);
}
QFrame#row { background: transparent; border: 1px solid transparent; border-radius: 14px; }
QFrame#row:hover { background: rgba(255,255,255,0.60); }
QFrame#row[selected="true"] {
  background: rgba(255,255,255,0.95);
  border: 1px solid rgba(29,43,39,0.07);
}
QFrame#tile {
  background: rgba(255,255,255,0.66);
  border: 1px solid rgba(29,43,39,0.07); border-radius: 16px;
}
QFrame#tile:hover { background: rgba(255,255,255,0.94); }
QFrame#tile[selected="true"] { border: 2px solid %1; background: rgba(255,255,255,0.94); }

/* ---- 按钮:胶囊,线性图标无底 ---- */
QPushButton {
  background: rgba(255,255,255,0.78); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 17px; padding: 8px 18px; color: #2c3f39;
}
QPushButton:hover { background: #ffffff; }
QPushButton:pressed { background: rgba(29,43,39,0.07); }
QPushButton:focus { border-color: %1; outline: none; }
QPushButton:disabled { color: #9db0a7; background: rgba(255,255,255,0.45); }
QPushButton#nav {
  background: transparent; border: 1px solid transparent; border-radius: 12px;
  padding: 9px 12px; text-align: left; font-size: 14px; color: #43554f;
  min-height: 22px;
}
QPushButton#nav:hover { background: rgba(255,255,255,0.55); }
QPushButton#nav:checked {
  background: rgba(255,255,255,0.95); color: #1d2b27; font-weight: 600;
  border-color: rgba(29,43,39,0.07);
}
QPushButton#ghost {
  background: rgba(255,255,255,0.72); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 16px; padding: 7px 18px; color: #2c3f39;
}
QPushButton#ghost:hover { background: #ffffff; }
QPushButton#ghost:pressed { background: rgba(29,43,39,0.07); }
QPushButton#primary {
  background: %1; border: 1px solid %1; border-radius: 16px;
  padding: 7px 20px; color: #ffffff; font-weight: 600;
}
QPushButton#primary:hover { background: %4; border-color: %4; }
QPushButton#primary:pressed { background: %4; border-color: %4; }
QPushButton#primary:disabled {
  background: #c3d2ca; border-color: #c3d2ca; color: #f2f6f3;
}
QPushButton#ghost:disabled { color: #9db0a7; }
QPushButton#textBtn {
  background: transparent; border: none; border-radius: 16px;
  padding: 6px; color: #43554f; min-height: 0;
}
QPushButton#textBtn:hover { background: rgba(255,255,255,0.70); }
QPushButton#textBtn:pressed { background: rgba(29,43,39,0.08); }
QPushButton#textBtn:disabled { background: transparent; color: #b7c4be; }
/* 通话圆形按钮:接听绿 / 挂断红 / 中性玻璃,图标白色线性 */
QPushButton#callGo {
  background: #2f9e63; border: none; border-radius: 28px; padding: 0;
}
QPushButton#callGo:hover { background: #35ad6d; }
QPushButton#callGo:pressed { background: #278855; }
QPushButton#callStop {
  background: #c94f45; border: none; border-radius: 28px; padding: 0;
}
QPushButton#callStop:hover { background: #d45a4f; }
QPushButton#callStop:pressed { background: #b2433a; }
QPushButton#callNeutral {
  background: rgba(255,255,255,0.80);
  border: 1px solid rgba(29,43,39,0.10); border-radius: 28px; padding: 0;
}
QPushButton#callNeutral:hover { background: #ffffff; }
QPushButton#callNeutral:pressed { background: rgba(29,43,39,0.07); }
QPushButton#callGo:disabled, QPushButton#callStop:disabled,
QPushButton#callNeutral:disabled { background: #cfdbd5; }

/* ---- 输入:胶囊 ---- */
QLineEdit {
  background: rgba(255,255,255,0.88); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 18px; padding: 8px 16px; min-height: 20px;
  selection-background-color: %2; selection-color: #1d2b27;
}
QLineEdit:focus { border-color: %1; background: #ffffff; }
QLineEdit:disabled { color: #9db0a7; background: rgba(255,255,255,0.50); }
/* 聊天输入在玻璃胶囊内:自身透明无边,胶囊即输入框 */
QLineEdit#composerInput {
  background: transparent; border: none; border-radius: 0; padding: 6px 4px;
}
QLineEdit#composerInput:focus { background: transparent; border: none; }
QPlainTextEdit, QTextEdit {
  background: rgba(255,255,255,0.85); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 14px; padding: 8px 12px;
  selection-background-color: %2; selection-color: #1d2b27;
}
QPlainTextEdit:focus, QTextEdit:focus { border-color: %1; background: #ffffff; }

/* ---- 下拉 / 勾选 / 标签页 / 菜单 / 滑杆 ---- */
QComboBox {
  background: rgba(255,255,255,0.85); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 14px; padding: 6px 14px; min-height: 20px;
}
QComboBox:hover { background: #ffffff; }
QComboBox:focus { border-color: %1; }
QComboBox::drop-down { border: none; width: 30px; }
QComboBox::down-arrow {
  image: url(:/chevron.svg); width: 13px; height: 13px; margin-right: 9px;
}
QComboBox QAbstractItemView {
  background: rgba(255,255,255,0.97); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 12px; padding: 5px; outline: none;
  selection-background-color: %2; selection-color: #1d2b27;
}
QCheckBox { background: transparent; spacing: 9px; padding: 3px 0; }
QCheckBox::indicator {
  width: 19px; height: 19px; border-radius: 6px;
  border: 1px solid rgba(29,43,39,0.22); background: rgba(255,255,255,0.85);
}
QCheckBox::indicator:hover { border-color: %1; }
QCheckBox::indicator:checked {
  background: %1; border-color: %1;
  image: url(:/check.svg);
}
QRadioButton { background: transparent; spacing: 9px; padding: 3px 0; }
QRadioButton::indicator {
  width: 18px; height: 18px; border-radius: 9px;
  border: 1px solid rgba(29,43,39,0.22); background: rgba(255,255,255,0.85);
}
QRadioButton::indicator:checked { background: %1; border-color: %1; }
QTabWidget { background: transparent; border: none; }
QTabWidget::pane {
  border: 0; background: transparent; margin-top: 8px;
}
QTabBar { background: transparent; }
QTabBar::tab {
  background: transparent; border: none; border-radius: 14px;
  padding: 7px 18px; margin-right: 6px; color: #6d7f79;
}
QTabBar::tab:hover { background: rgba(255,255,255,0.60); color: #43554f; }
QTabBar::tab:selected {
  background: rgba(255,255,255,0.94); color: #1d2b27; font-weight: 600;
}
QMenu {
  background: rgba(255,255,255,0.97); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 14px; padding: 6px;
}
QMenu::item { padding: 7px 26px 7px 14px; border-radius: 9px; }
QMenu::item:selected { background: %2; color: #1d2b27; }
QMenu::separator { height: 1px; background: rgba(29,43,39,0.08); margin: 5px 10px; }
QSlider::groove:horizontal {
  height: 5px; border-radius: 3px; background: rgba(29,43,39,0.16);
}
QSlider::sub-page:horizontal { background: %1; border-radius: 3px; }
QSlider::handle:horizontal {
  width: 17px; height: 17px; margin: -6px 0; border-radius: 9px;
  background: #ffffff; border: 1px solid rgba(29,43,39,0.14);
}
QSpinBox {
  background: rgba(255,255,255,0.85); border: 1px solid rgba(29,43,39,0.10);
  border-radius: 12px; padding: 5px 12px;
}
QSpinBox:focus { border-color: %1; }

/* ---- 进度 / 滚动 / 状态栏 ---- */
QProgressBar {
  background: rgba(29,43,39,0.10); border: none; border-radius: 3px;
  height: 6px; text-align: center; color: transparent;
}
QProgressBar::chunk { background: %1; border-radius: 3px; }
QScrollArea { background: transparent; border: none; }
QScrollArea > QWidget > QWidget { background: transparent; }
QScrollBar:vertical { background: transparent; width: 7px; margin: 3px 1px; }
QScrollBar::handle:vertical {
  background: rgba(109,127,121,0.30); border-radius: 3px; min-height: 38px;
}
QScrollBar::handle:vertical:hover { background: rgba(109,127,121,0.55); }
QScrollBar:horizontal { background: transparent; height: 7px; margin: 1px 3px; }
QScrollBar::handle:horizontal {
  background: rgba(109,127,121,0.30); border-radius: 3px; min-width: 38px;
}
QScrollBar::handle:horizontal:hover { background: rgba(109,127,121,0.55); }
QScrollBar::add-line, QScrollBar::sub-line { width: 0; height: 0; }
QScrollBar::add-page, QScrollBar::sub-page { background: transparent; }
QStatusBar {
  background: rgba(255,255,255,0.42);
  border-top: 1px solid rgba(29,43,39,0.06);
  font-size: 12px; color: #43554f;
}
QMessageBox QLabel { font-size: 13px; color: #1d2b27; }
QMessageBox QPushButton { min-width: 88px; }
QListWidget, QTreeWidget, QTableWidget {
  background: rgba(255,255,255,0.86);
  border: 1px solid rgba(29,43,39,0.08); border-radius: 14px;
  padding: 5px; outline: none;
  selection-background-color: %2; selection-color: #1d2b27;
}
QSplitter::handle { background: transparent; }
QSplitter::handle:horizontal { width: 7px; }
QSplitter::handle:vertical { height: 7px; }
QStatusBar::item { border: none; }
)")
      .arg(skin.accent.name(), skin.bubble.name(), skin.base.name(),
           accentPressed.name(), skin.card.name());
}
