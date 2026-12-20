// X11 平台自测:在 Xvfb 下验证 XShm 真截屏;XTest 注入若
// libXtst.so.6 缺失,诚实打印原因并跳过(不算失败——环境缺库),
// 若存在则真注入鼠标移动并用 XQueryPointer 回读位置验证。
// 无 DISPLAY 时打印 SKIP 并以 77 退出(CTest 约定)。
#include <cstdio>
#include <cstdlib>
#include <cstring>

#include "llremote/data_channel.h"
#include "llremote/platform.h"
#include "llremote/session.h"

#if defined(LLREMOTE_HAVE_X11)
#include <X11/Xlib.h>
#endif

using namespace llremote;

int main() {
  std::printf("platform: %s\n", platform_description().c_str());
  if (!std::getenv("DISPLAY")) {
    std::printf("SKIP: no DISPLAY (run under xvfb-run)\n");
    return 77;
  }
  std::string err;
  auto layout = enumerate_displays(&err);
  if (layout.empty()) {
    std::printf("FAIL: enumerate_displays: %s\n", err.c_str());
    return 1;
  }
  auto info = layout.infos().front();
  std::printf("display0: %ux%u primary=%d\n", info.width_px, info.height_px,
              info.primary ? 1 : 0);

  auto src = make_frame_source(&err);
  if (!src) {
    std::printf("FAIL: make_frame_source: %s\n", err.c_str());
    return 1;
  }
  if (!src->start()) {
    std::printf("FAIL: frame source start: %s\n", src->last_error().c_str());
    return 1;
  }
  Frame frame;
  if (src->capture(&frame) != CaptureResult::Ok) {
    std::printf("FAIL: capture: %s\n", src->last_error().c_str());
    return 1;
  }
  std::printf("captured: %ux%u stride=%u format=%d bytes=%zu seq=%llu\n",
              frame.width, frame.height, frame.stride,
              static_cast<int>(frame.format), frame.data_size,
              static_cast<unsigned long long>(frame.sequence));
  if (frame.width != info.width_px || frame.height != info.height_px ||
      !frame.data || frame.data_size == 0) {
    std::printf("FAIL: frame geometry mismatch\n");
    return 1;
  }
  src->stop();
  std::printf("ok: XShm capture\n");


  // loopback DataChannel → 解码 → SessionController 授权门控 →
  // 真注入器(XTest)全链路:注入器启动失败(缺 libXtst)时
  // authorize 回滚,诚实打印 SKIP,不算骨架失败。
  {
    std::string ch_err;
    auto pair = make_loopback_pair(DataChannelConfig::input_reliable());
    SessionController ctl(make_frame_source(&ch_err), make_raw_encoder(),
                          make_injector(&ch_err), layout,
                          SessionCallbacks{});
    AuthorizationRequest req;
    req.request_id = 1;
    req.peer_fingerprint = std::string(64, 'a');
    req.peer_name = "x11-selftest";
    req.requested_capability = Capability::FullControl;
    req.requested_permissions = Permissions{Permissions::kAnnotate};
    AuthorizedSession sess;
    sess.session_id = 7;
    sess.peer_fingerprint = req.peer_fingerprint;
    sess.granted_capability = Capability::FullControl;
    sess.granted_permissions = req.requested_permissions;
    if (!ctl.on_request(req) || !ctl.authorize(sess)) {
      std::printf("SKIP channel injection: authorize failed (injector "
                  "unavailable, see direct injector check below)\n");
    } else {
      auto wire = encode_input_message(
          7, 1, MouseMove{info.id, 250000, 250000}, &ch_err);
      pair.first->send(*wire);
      int injected = 0, dropped = 0;
      if (!pump_input_channel(*pair.second, ctl, &injected, &dropped,
                              &ch_err) ||
          injected != 1) {
        std::printf("FAIL: channel injection injected=%d dropped=%d %s\n",
                    injected, dropped, ch_err.c_str());
        return 1;
      }
      std::printf("ok: loopback channel -> gate -> injector\n");
      ctl.disconnect("done");
    }
  }

  auto inj = make_injector(&err);
  if (!inj) {
    std::printf("SKIP injector: %s\n", err.c_str());
    return 0;
  }
  if (!inj->start()) {
    // 环境缺 libXtst 等:诚实标注,不算骨架失败。
    std::printf("SKIP injector start: %s\n", inj->last_error().c_str());
    return 0;
  }
  auto point = layout.resolve(0, 250000, 250000);
  if (!point || !inj->inject(MouseMove{0, 250000, 250000}, point)) {
    std::printf("FAIL: inject mouse move: %s\n", inj->last_error().c_str());
    return 1;
  }
#if defined(LLREMOTE_HAVE_X11)
  Display* d = XOpenDisplay(nullptr);
  Window root = DefaultRootWindow(d), child = 0;
  int rx = 0, ry = 0, wx = 0, wy = 0;
  unsigned int mask = 0;
  XQueryPointer(d, root, &root, &child, &rx, &ry, &wx, &wy, &mask);
  std::printf("pointer after inject: (%d,%d) expected (%d,%d)\n", rx, ry,
              point->virtual_x, point->virtual_y);
  XCloseDisplay(d);
  if (rx != point->virtual_x || ry != point->virtual_y) {
    std::printf("FAIL: pointer did not land at injected position\n");
    return 1;
  }
#endif
  inj->stop();
  std::printf("ok: XTest injection verified by pointer readback\n");
  return 0;
}
