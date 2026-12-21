// llremote/display_map.h — 多显示器坐标映射。
//
// 线上坐标:目标显示器内归一化定点 micro(0..=kNormMax)+ display_id,
// 与分辨率/缩放/原点无关,主控窗口大小变化不影响协议。
// 被控本机映射:micro → 该显示器像素 → 虚拟桌面坐标(加原点)。
// 原点只存在于被控本机布局(内核 DisplayInfo 不带原点,见 types.h)。
//
// 映射规则(确定性,自测锁定):
//   px = min(width-1, micro * width / kNormMax)   // micro=kNormMax → 最后一列
//   micro = px * kNormMax / width                 // px=width-1 → <kNormMax
// 逻辑尺寸 = 物理像素 / (scale_milli/1000),供 UI 标注层换算;
// 注入一律用物理像素(平台注入 API 均为物理坐标,高 DPI 下注意
// Windows 需进程声明 Per-Monitor DPI awareness,否则坐标被虚拟化)。
#pragma once

#include <cstdint>
#include <optional>
#include <vector>

#include "llremote/frame.h"
#include "llremote/types.h"

namespace llremote {

struct DisplayRect {
  DisplayInfo info;
  int32_t origin_x = 0;  // 虚拟桌面原点(可为负,副屏在左/上时)
  int32_t origin_y = 0;
};

struct ResolvedPoint {
  uint16_t display_id = 0;
  int32_t px = 0;         // 显示器内像素
  int32_t py = 0;
  int32_t virtual_x = 0;  // 虚拟桌面像素(origin + px)
  int32_t virtual_y = 0;
};

class DisplayLayout {
 public:
  /// displays 为空 = 平台未声明:resolve 一律失败,调用方按
  /// "不校验 display_id、坐标按主屏"降级处理须显式决定,不在此猜测。
  explicit DisplayLayout(std::vector<DisplayRect> displays)
      : displays_(std::move(displays)) {}

  /// 仅有 DisplayInfo(无原点)时按从左到右横向拼接推定原点。
  /// 这是降级推定,真实布局应由平台层枚举(DXGI/RandR/NSScreen)给出。
  static DisplayLayout from_infos_side_by_side(const std::vector<DisplayInfo>& infos);

  bool empty() const { return displays_.empty(); }
  const std::vector<DisplayRect>& displays() const { return displays_; }
  std::vector<DisplayInfo> infos() const;
  const DisplayRect* find(uint16_t display_id) const;
  const DisplayRect* primary() const;

  /// micro 坐标 → 像素。display_id 不在表内或坐标越界返回 nullopt。
  std::optional<ResolvedPoint> resolve(uint16_t display_id, uint32_t x_micro,
                                       uint32_t y_micro) const;
  /// 虚拟桌面像素 → (display_id, micro)。落在显示器间隙返回 nullopt。
  std::optional<std::pair<uint16_t, std::pair<uint32_t, uint32_t>>>
  unresolve(int32_t virtual_x, int32_t virtual_y) const;

  /// 虚拟桌面包围盒(Windows SendInput 归一化 0..65535 需要)。
  Rect virtual_bounds() const;

 private:
  std::vector<DisplayRect> displays_;
};

}  // namespace llremote
