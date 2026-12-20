#include "llremote/display_map.h"

#include <algorithm>

namespace llremote {

DisplayLayout DisplayLayout::from_infos_side_by_side(
    const std::vector<DisplayInfo>& infos) {
  std::vector<DisplayRect> rects;
  int32_t x = 0;
  for (const auto& info : infos) {
    rects.push_back(DisplayRect{info, x, 0});
    x += static_cast<int32_t>(info.width_px);
  }
  return DisplayLayout(std::move(rects));
}

std::vector<DisplayInfo> DisplayLayout::infos() const {
  std::vector<DisplayInfo> out;
  out.reserve(displays_.size());
  for (const auto& d : displays_) out.push_back(d.info);
  return out;
}

const DisplayRect* DisplayLayout::find(uint16_t display_id) const {
  for (const auto& d : displays_)
    if (d.info.id == display_id) return &d;
  return nullptr;
}

const DisplayRect* DisplayLayout::primary() const {
  for (const auto& d : displays_)
    if (d.info.primary) return &d;
  return displays_.empty() ? nullptr : &displays_.front();
}

std::optional<ResolvedPoint> DisplayLayout::resolve(uint16_t display_id,
                                                    uint32_t x_micro,
                                                    uint32_t y_micro) const {
  const DisplayRect* d = find(display_id);
  if (!d || x_micro > kNormMax || y_micro > kNormMax) return std::nullopt;
  auto axis = [](uint32_t micro, uint32_t size) -> int32_t {
    uint64_t px = static_cast<uint64_t>(micro) * size / kNormMax;
    if (px >= size) px = size - 1;
    return static_cast<int32_t>(px);
  };
  ResolvedPoint p;
  p.display_id = display_id;
  p.px = axis(x_micro, d->info.width_px);
  p.py = axis(y_micro, d->info.height_px);
  p.virtual_x = d->origin_x + p.px;
  p.virtual_y = d->origin_y + p.py;
  return p;
}

std::optional<std::pair<uint16_t, std::pair<uint32_t, uint32_t>>>
DisplayLayout::unresolve(int32_t virtual_x, int32_t virtual_y) const {
  for (const auto& d : displays_) {
    int32_t lx = virtual_x - d.origin_x;
    int32_t ly = virtual_y - d.origin_y;
    if (lx < 0 || ly < 0 || lx >= static_cast<int32_t>(d.info.width_px) ||
        ly >= static_cast<int32_t>(d.info.height_px))
      continue;
    uint32_t mx = static_cast<uint32_t>(
        static_cast<uint64_t>(lx) * kNormMax / d.info.width_px);
    uint32_t my = static_cast<uint32_t>(
        static_cast<uint64_t>(ly) * kNormMax / d.info.height_px);
    return std::make_pair(d.info.id, std::make_pair(mx, my));
  }
  return std::nullopt;
}

Rect DisplayLayout::virtual_bounds() const {
  if (displays_.empty()) return Rect{};
  int32_t x0 = displays_[0].origin_x, y0 = displays_[0].origin_y;
  int32_t x1 = x0 + static_cast<int32_t>(displays_[0].info.width_px);
  int32_t y1 = y0 + static_cast<int32_t>(displays_[0].info.height_px);
  for (const auto& d : displays_) {
    x0 = std::min(x0, d.origin_x);
    y0 = std::min(y0, d.origin_y);
    x1 = std::max(x1, d.origin_x + static_cast<int32_t>(d.info.width_px));
    y1 = std::max(y1, d.origin_y + static_cast<int32_t>(d.info.height_px));
  }
  return Rect{x0, y0, x1 - x0, y1 - y0};
}

}  // namespace llremote
