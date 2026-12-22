// 被控输入注入(3.1.0):DataChannel / remoteInput 事件
// -> 本机键鼠。Windows SendInput;Linux X11 XTest
// (dlopen libX11/libXtst,Wayland 无 DISPLAY 时如实
// 报错不假装注入)。调用方(MainWindow)先过会话权限
// (grantedInput)再调本函数;剪贴板由调用方处理。
#include <QJsonObject>
#include <QString>
#include <QtGlobal>

#include "media.h"
#include "webrtc_sessions.h"
#include <QGuiApplication>
#include <QScreen>

namespace {

// llcore emits HID keyboard usages and zero-based mouse buttons on the
// signal path. Normalize them to the same Qt events as the data channel.
int qtKeyFromHid(int code) {
  if ((code >> 16) != 7) return 0;
  const int usage = code & 0xffff;
  if (usage >= 4 && usage <= 29) return 'A' + usage - 4;
  if (usage >= 30 && usage <= 38) return '1' + usage - 30;
  if (usage >= 58 && usage <= 69) return Qt::Key_F1 + usage - 58;
  switch (usage) {
  case 39: return '0';
  case 0xe0: return Qt::Key_Control;
  case 0xe1: return Qt::Key_Shift;
  case 0xe2: return Qt::Key_Alt;
  case 0xe3: return Qt::Key_Meta;
  case 40: return Qt::Key_Return;
  case 41: return Qt::Key_Escape;
  case 42: return Qt::Key_Backspace;
  case 43: return Qt::Key_Tab;
  case 44: return Qt::Key_Space;
  case 73: return Qt::Key_Insert;
  case 74: return Qt::Key_Home;
  case 75: return Qt::Key_PageUp;
  case 76: return Qt::Key_Delete;
  case 77: return Qt::Key_End;
  case 78: return Qt::Key_PageDown;
  case 79: return Qt::Key_Right;
  case 80: return Qt::Key_Left;
  case 81: return Qt::Key_Down;
  case 82: return Qt::Key_Up;
  default: return 0;
  }
}

struct PointerState {
  double x = 0.5;
  double y = 0.5;
  bool down = false;
};

} // namespace

#ifdef _WIN32

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

namespace {

WORD qtKeyToVk(int key, const QString &text) {
  switch (key) {
  case 0x01000000: return VK_ESCAPE;   // Qt::Key_Escape
  case 0x01000004: return VK_RETURN;   // Qt::Key_Return
  case 0x01000005: return VK_RETURN;   // Qt::Key_Enter
  case 0x01000003: return VK_BACK;     // Qt::Key_Backspace
  case 0x01000001: return VK_TAB;      // Qt::Key_Tab
  case 0x01000007: return VK_DELETE;   // Qt::Key_Delete
  case 0x01000010: return VK_HOME;     // Qt::Key_Home
  case 0x01000011: return VK_END;      // Qt::Key_End
  case 0x01000016: return VK_PRIOR;    // Qt::Key_PageUp
  case 0x01000017: return VK_NEXT;     // Qt::Key_PageDown
  case 0x01000012: return VK_LEFT;     // Qt::Key_Left
  case 0x01000013: return VK_UP;       // Qt::Key_Up
  case 0x01000014: return VK_RIGHT;    // Qt::Key_Right
  case 0x01000015: return VK_DOWN;     // Qt::Key_Down
  case 0x01000020: return VK_SHIFT;    // Qt::Key_Shift
  case 0x01000022: return VK_LWIN;
  case 0x01000021: return VK_CONTROL;  // Qt::Key_Control
  case 0x01000023: return VK_MENU;     // Qt::Key_Alt
  default: break;
  }
  if (key >= 0x01000030 && key <= 0x0100003b) // F1..F12
    return static_cast<WORD>(VK_F1 + (key - 0x01000030));
  if (!text.isEmpty()) {
    const SHORT vk = VkKeyScanW(text.at(0).unicode());
    if (vk != -1)
      return static_cast<WORD>(vk & 0xff);
  }
  if (key >= 0x20 && key < 0x7f)
    return static_cast<WORD>(key);
  return 0;
}

int g_displayIndex = 0;
void sendMouse(DWORD flags, double x, double y, DWORD data = 0) {
  // 归一化坐标是「所选显示器内」坐标,不是整个虚拟桌面:
  // 先落到该屏物理像素,再换算虚拟桌面 0..65535。
  // 旧版直接映射虚拟桌面,多屏时指针必偏移/缩放错。
  const QList<QScreen *> screens = QGuiApplication::screens();
  QScreen *screen = screens.value(g_displayIndex, QGuiApplication::primaryScreen());
  double vx = qBound(0.0, x, 1.0), vy = qBound(0.0, y, 1.0);
  if (screen) {
    const QRect g = screen->geometry();
    const double dpr = screen->devicePixelRatio();
    const int px = qRound((g.x() + vx * g.width()) * dpr);
    const int py = qRound((g.y() + vy * g.height()) * dpr);
    const int vl = GetSystemMetrics(SM_XVIRTUALSCREEN);
    const int vt = GetSystemMetrics(SM_YVIRTUALSCREEN);
    const int vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    const int vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (vw > 1 && vh > 1) {
      vx = qBound(0.0, double(px - vl) / (vw - 1), 1.0);
      vy = qBound(0.0, double(py - vt) / (vh - 1), 1.0);
    }
  }
  INPUT input{};
  input.type = INPUT_MOUSE;
  input.mi.dx = static_cast<LONG>(vx * 65535.0);
  input.mi.dy = static_cast<LONG>(vy * 65535.0);
  input.mi.mouseData = data;
  input.mi.dwFlags = flags | MOUSEEVENTF_ABSOLUTE |
                     MOUSEEVENTF_VIRTUALDESK;
  SendInput(1, &input, sizeof(INPUT));
}

} // namespace

static QString injectPlatformEvent(const QJsonObject &event) {
  static PointerState state;
  const QString kind = event.value(QStringLiteral("kind")).toString();
  if (kind == QStringLiteral("displaySelect")) {
    g_displayIndex = qBound(0, event.value(QStringLiteral("index")).toInt(0), 7);
    return {};
  }
  if (kind == QStringLiteral("mediaQuality"))
    return {};
  const double x = event.value(QStringLiteral("x")).toDouble(state.x);
  const double y = event.value(QStringLiteral("y")).toDouble(state.y);
  if (kind == QStringLiteral("pointerDown") ||
      kind == QStringLiteral("pointerUp") ||
      kind == QStringLiteral("pointerMove")) {
    state.x = x;
    state.y = y;
    const int button = event.value(QStringLiteral("button")).toInt(1);
    if (kind == QStringLiteral("pointerMove")) {
      sendMouse(MOUSEEVENTF_MOVE, x, y);
    } else if (kind == QStringLiteral("pointerDown")) {
      state.down = true;
      sendMouse(MOUSEEVENTF_MOVE, x, y);
      sendMouse(button == 2 ? MOUSEEVENTF_RIGHTDOWN
                : button == 4 ? MOUSEEVENTF_MIDDLEDOWN
                              : MOUSEEVENTF_LEFTDOWN,
                x, y);
    } else {
      state.down = false;
      sendMouse(button == 2 ? MOUSEEVENTF_RIGHTUP
                : button == 4 ? MOUSEEVENTF_MIDDLEUP
                              : MOUSEEVENTF_LEFTUP,
                x, y);
    }
    return {};
  }
  if (kind == QStringLiteral("wheel")) {
    const double deltaY = event.contains(QStringLiteral("deltaYMilli"))
                              ? event.value(QStringLiteral("deltaYMilli"))
                                        .toVariant()
                                        .toLongLong() /
                                    1000.0
                              : event.value(QStringLiteral("deltaY"))
                                    .toDouble();
    sendMouse(MOUSEEVENTF_MOVE, x, y);
    sendMouse(MOUSEEVENTF_WHEEL, x, y,
              static_cast<DWORD>(static_cast<int>(qBound(-100.0, deltaY, 100.0) * WHEEL_DELTA)));
    return {};
  }
  if (kind == QStringLiteral("keyDown") ||
      kind == QStringLiteral("keyUp")) {
    const bool down = kind == QStringLiteral("keyDown");
    const QString text = event.value(QStringLiteral("text")).toString();
    const WORD vk = qtKeyToVk(
        event.value(QStringLiteral("key")).toInt(), text);
    if (vk == 0) {
      if (down && !text.isEmpty()) {
        // 无 VK 映射的文本走 Unicode 注入。
        for (const QChar ch : text) {
          INPUT inputs[2]{};
          inputs[0].type = INPUT_KEYBOARD;
          inputs[0].ki.wScan = ch.unicode();
          inputs[0].ki.dwFlags = KEYEVENTF_UNICODE;
          inputs[1] = inputs[0];
          inputs[1].ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
          SendInput(2, inputs, sizeof(INPUT));
        }
        return {};
      }
      return QStringLiteral("按键无 Windows VK 映射,未注入");
    }
    INPUT input{};
    input.type = INPUT_KEYBOARD;
    input.ki.wVk = vk;
    input.ki.dwFlags = down ? 0 : KEYEVENTF_KEYUP;
    SendInput(1, &input, sizeof(INPUT));
    return {};
  }
  if (kind == QStringLiteral("textInput") ||
      kind == QStringLiteral("text_input")) {
    const QString text = event.value(QStringLiteral("text")).toString();
    for (const QChar ch : text) {
      INPUT inputs[2]{};
      inputs[0].type = INPUT_KEYBOARD;
      inputs[0].ki.wScan = ch.unicode();
      inputs[0].ki.dwFlags = KEYEVENTF_UNICODE;
      inputs[1] = inputs[0];
      inputs[1].ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
      SendInput(2, inputs, sizeof(INPUT));
    }
    return {};
  }
  if (kind == QStringLiteral("clipboard"))
    return QStringLiteral("剪贴板事件由调用方处理");
  return QStringLiteral("未知输入事件 kind=%1,未注入").arg(kind);
}

#elif defined(__linux__)

#include <dlfcn.h>

namespace {

// X11/XTest 最小 dlopen 绑定(不链 libX11,无 X 环境
// 也能启动;注入时才加载,失败如实报错)。
struct X11 {
  void *x11 = nullptr;
  void *xtst = nullptr;
  void *display = nullptr;
  QString error;

  using OpenDisplayFn = void *(*)(const char *);
  using DefaultRootWindowFn = unsigned long (*)(void *);
  using DisplayWidthFn = int (*)(void *, int);
  using DisplayHeightFn = int (*)(void *, int);
  using DefaultScreenFn = int (*)(void *);
  using FlushFn = int (*)(void *);
  using FakeMotionFn = int (*)(void *, int, int, int, unsigned long);
  using FakeButtonFn = int (*)(void *, unsigned int, int, unsigned long);
  using FakeKeyFn = int (*)(void *, unsigned int, int, unsigned long);
  using KeysymToKeycodeFn = unsigned char (*)(void *, unsigned long);
  using StringToKeysymFn = unsigned long (*)(const char *);

  OpenDisplayFn openDisplay = nullptr;
  DefaultRootWindowFn rootWindow = nullptr;
  DisplayWidthFn displayWidth = nullptr;
  DisplayHeightFn displayHeight = nullptr;
  DefaultScreenFn defaultScreen = nullptr;
  FlushFn flush = nullptr;
  FakeMotionFn fakeMotion = nullptr;
  FakeButtonFn fakeButton = nullptr;
  FakeKeyFn fakeKey = nullptr;
  KeysymToKeycodeFn keysymToKeycode = nullptr;
  StringToKeysymFn stringToKeysym = nullptr;

  bool load() {
    if (display != nullptr)
      return true;
    if (!error.isEmpty())
      return false;
    x11 = dlopen("libX11.so.6", RTLD_NOW);
    xtst = dlopen("libXtst.so.6", RTLD_NOW);
    if (x11 == nullptr || xtst == nullptr) {
      error = QStringLiteral(
          "Linux 输入注入不可用:缺 libX11/libXtst(XTest)");
      return false;
    }
    openDisplay = reinterpret_cast<OpenDisplayFn>(
        dlsym(x11, "XOpenDisplay"));
    rootWindow = reinterpret_cast<DefaultRootWindowFn>(
        dlsym(x11, "XDefaultRootWindow"));
    displayWidth =
        reinterpret_cast<DisplayWidthFn>(dlsym(x11, "XDisplayWidth"));
    displayHeight =
        reinterpret_cast<DisplayHeightFn>(dlsym(x11, "XDisplayHeight"));
    defaultScreen =
        reinterpret_cast<DefaultScreenFn>(dlsym(x11, "XDefaultScreen"));
    flush = reinterpret_cast<FlushFn>(dlsym(x11, "XFlush"));
    keysymToKeycode = reinterpret_cast<KeysymToKeycodeFn>(
        dlsym(x11, "XKeysymToKeycode"));
    stringToKeysym = reinterpret_cast<StringToKeysymFn>(
        dlsym(x11, "XStringToKeysym"));
    fakeMotion = reinterpret_cast<FakeMotionFn>(
        dlsym(xtst, "XTestFakeMotionEvent"));
    fakeButton = reinterpret_cast<FakeButtonFn>(
        dlsym(xtst, "XTestFakeButtonEvent"));
    fakeKey =
        reinterpret_cast<FakeKeyFn>(dlsym(xtst, "XTestFakeKeyEvent"));
    if (openDisplay == nullptr || fakeMotion == nullptr ||
        fakeButton == nullptr || fakeKey == nullptr) {
      error = QStringLiteral("Linux 输入注入不可用:XTest 符号缺失");
      return false;
    }
    display = openDisplay(nullptr);
    if (display == nullptr) {
      error = QStringLiteral(
          "Linux 输入注入不可用:无 X11 DISPLAY"
          "(Wayland 下 XTest 注入不了,需门户授权,暂不支持)");
      return false;
    }
    return true;
  }

  int screenWidth() {
    return displayWidth != nullptr && defaultScreen != nullptr
               ? displayWidth(display, defaultScreen(display))
               : 1920;
  }
  int screenHeight() {
    return displayHeight != nullptr && defaultScreen != nullptr
               ? displayHeight(display, defaultScreen(display))
               : 1080;
  }
  void move(double x, double y) {
    fakeMotion(display, -1,
               static_cast<int>(qBound(0.0, x, 1.0) * screenWidth()),
               static_cast<int>(qBound(0.0, y, 1.0) * screenHeight()),
               0);
    flush(display);
  }
  void button(unsigned int btn, bool pressed) {
    fakeButton(display, btn, pressed ? 1 : 0, 0);
    flush(display);
  }
  bool key(unsigned long keysym, bool pressed) {
    if (keysymToKeycode == nullptr || keysym == 0)
      return false;
    const unsigned char code = keysymToKeycode(display, keysym);
    if (code == 0)
      return false;
    fakeKey(display, code, pressed ? 1 : 0, 0);
    flush(display);
    return true;
  }
};

unsigned long qtKeyToKeysym(X11 &x11, int key, const QString &text) {
  const char *name = nullptr;
  switch (key) {
  case 0x01000000: name = "Escape"; break;
  case 0x01000004:
  case 0x01000005: name = "Return"; break;
  case 0x01000003: name = "BackSpace"; break;
  case 0x01000001: name = "Tab"; break;
  case 0x01000007: name = "Delete"; break;
  case 0x01000010: name = "Home"; break;
  case 0x01000011: name = "End"; break;
  case 0x01000016: name = "Prior"; break;
  case 0x01000017: name = "Next"; break;
  case 0x01000012: name = "Left"; break;
  case 0x01000013: name = "Up"; break;
  case 0x01000014: name = "Right"; break;
  case 0x01000015: name = "Down"; break;
  case 0x01000020: name = "Shift_L"; break;
  case 0x01000022: name = "Super_L"; break;
  case 0x01000021: name = "Control_L"; break;
  case 0x01000023: name = "Alt_L"; break;
  default: break;
  }
  if (name != nullptr && x11.stringToKeysym != nullptr)
    return x11.stringToKeysym(name);
  if (key >= 0x01000030 && key <= 0x0100003b &&
      x11.stringToKeysym != nullptr) {
    const QByteArray f =
        QStringLiteral("F%1").arg(key - 0x01000030 + 1).toLatin1();
    return x11.stringToKeysym(f.constData());
  }
  if (!text.isEmpty()) {
    const ushort unicode = text.at(0).unicode();
    // Latin-1 keysym 与 unicode 同值;其余用 Unicode keysym
    // 区间(0x01000000+codepoint),XKeysymToKeycode 多数
    // 键盘布局无此键时返回 0,调用方如实报错。
    return unicode < 0x100 ? unicode : 0x01000000UL + unicode;
  }
  if (key >= 0x20 && key < 0x7f)
    return static_cast<unsigned long>(key);
  return 0;
}

} // namespace

static QString injectPlatformEvent(const QJsonObject &event) {
  static X11 x11;
  static PointerState state;
  if (!x11.load())
    return x11.error;
  const QString kind = event.value(QStringLiteral("kind")).toString();
  const double x = event.value(QStringLiteral("x")).toDouble(state.x);
  const double y = event.value(QStringLiteral("y")).toDouble(state.y);
  if (kind == QStringLiteral("pointerDown") ||
      kind == QStringLiteral("pointerUp") ||
      kind == QStringLiteral("pointerMove")) {
    state.x = x;
    state.y = y;
    const int button = event.value(QStringLiteral("button")).toInt(1);
    x11.move(x, y);
    if (kind != QStringLiteral("pointerMove")) {
      const unsigned int btn = button == 2 ? 3 : button == 4 ? 2 : 1;
      x11.button(btn, kind == QStringLiteral("pointerDown"));
      state.down = kind == QStringLiteral("pointerDown");
    }
    return {};
  }
  if (kind == QStringLiteral("wheel")) {
    const double deltaY = event.contains(QStringLiteral("deltaYMilli"))
                              ? event.value(QStringLiteral("deltaYMilli"))
                                        .toVariant()
                                        .toLongLong() /
                                    1000.0
                              : event.value(QStringLiteral("deltaY"))
                                    .toDouble();
    x11.move(x, y);
    if (deltaY == 0) return {};
    const int clicks = qMax(1, qRound(qMin(100.0, qAbs(deltaY))));
    for (int i = 0; i < clicks; ++i) {
      x11.button(deltaY >= 0 ? 4 : 5, true);
      x11.button(deltaY >= 0 ? 4 : 5, false);
    }
    return {};
  }
  if (kind == QStringLiteral("keyDown") ||
      kind == QStringLiteral("keyUp")) {
    const bool down = kind == QStringLiteral("keyDown");
    const unsigned long keysym = qtKeyToKeysym(
        x11, event.value(QStringLiteral("key")).toInt(),
        event.value(QStringLiteral("text")).toString());
    if (!x11.key(keysym, down))
      return QStringLiteral("按键无 X11 keycode 映射,未注入");
    return {};
  }
  if (kind == QStringLiteral("textInput") ||
      kind == QStringLiteral("text_input")) {
    const QString text = event.value(QStringLiteral("text")).toString();
    for (const QChar ch : text) {
      const unsigned long keysym =
          ch.unicode() < 0x100 ? ch.unicode()
                               : 0x01000000UL + ch.unicode();
      if (!x11.key(keysym, true) || !x11.key(keysym, false))
        return QStringLiteral("文本字符无 X11 keycode 映射,注入中断");
    }
    return {};
  }
  if (kind == QStringLiteral("clipboard"))
    return QStringLiteral("剪贴板事件由调用方处理");
  return QStringLiteral("未知输入事件 kind=%1,未注入").arg(kind);
}

#else

static QString injectPlatformEvent(const QJsonObject &) {
  return QStringLiteral("本平台输入注入未实现");
}

#endif

QString injectRemoteInputEvent(const QJsonObject &event) {
  const QString kind = event.value("kind").toString();
  if (kind == QStringLiteral("mouse_move")) {
    auto normalized = event;
    normalized["kind"] = QStringLiteral("pointerMove");
    return injectPlatformEvent(normalized);
  }
  if (kind == QStringLiteral("mouse_button")) {
    const int button = event.value("button").toInt(-1);
    if (button < 0 || button > 2) return QStringLiteral("暂不支持该鼠标按键");
    auto normalized = event;
    normalized["button"] = 1 << button;
    normalized["kind"] = event.value("pressed").toBool()
                             ? QStringLiteral("pointerDown") : QStringLiteral("pointerUp");
    return injectPlatformEvent(normalized);
  }
  if (kind == QStringLiteral("key")) {
    const int key = qtKeyFromHid(event.value("code").toInt());
    if (!key) return QStringLiteral("暂不支持该键盘按键");
    auto normalized = event;
    normalized["key"] = key;
    normalized["kind"] = event.value("pressed").toBool()
                             ? QStringLiteral("keyDown") : QStringLiteral("keyUp");
    return injectPlatformEvent(normalized);
  }
  return injectPlatformEvent(event);
}
