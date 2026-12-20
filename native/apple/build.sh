#!/usr/bin/env bash
# LittleLaw Apple 壳构建脚本。
#
# 未验证声明：编写环境无 Xcode/Swift/cargo，本脚本从未成功跑完过。
# 它把「应该执行的命令」按顺序写清并做工具存在性检查，
# 首次在 Mac 上跑时逐段看报错修正，不要假设一次通过。
#
# 用法：
#   ./build.sh core         # cargo 交叉编译 llcore 四个 Apple target，
#                           # 产物拷到 Libs/<triple>/libllcore.a
#   ./build.sh xcframework  # core + 打 Libs/llcore.xcframework（供 Xcode 嵌入）
#   ./build.sh mac          # core + swift build（macOS 骨架预览）
#   ./build.sh test         # core + swift test
#   ./build.sh ios          # 打印 Xcode 真机步骤（无 .xcodeproj，不能自动构建）
set -euo pipefail

cd "$(dirname "$0")"
APPLE_DIR="$PWD"
NATIVE_DIR="$(cd ../ && pwd)"
LIBS_DIR="$APPLE_DIR/Libs"
PROFILE="${PROFILE:-release}"

# iOS 真机 / iOS 模拟器(Apple Silicon) / macOS(Apple Silicon) / macOS(Intel)。
# Intel 模拟器 x86_64-apple-ios 如需支持自行加，XCFramework 合并规则见下。
TARGETS=(
  aarch64-apple-ios
  aarch64-apple-ios-sim
  aarch64-apple-darwin
  x86_64-apple-darwin
)

die() { echo "错误：$*" >&2; exit 1; }

require() {
  command -v "$1" >/dev/null 2>&1 || die "找不到 $1。$2"
}

build_core() {
  require cargo "请先装 Rust 工具链（https://rustup.rs），并确认在 Mac 上运行。"
  require rustup "交叉编译 Apple target 需要 rustup 管理 target。"
  # ring（rustls 后端）与 rusqlite bundled 在 Apple target 上需要
  # Xcode 的 clang/SDK；无 Xcode 时 cargo build 大概率在此失败。
  require xcrun "请先装 Xcode 并跑一次 xcode-select --install / 同意许可。"

  for target in "${TARGETS[@]}"; do
    echo "==> rustup target add $target"
    rustup target add "$target"
    echo "==> cargo build -p llcore --$PROFILE --target $target"
    # 在 native/ workspace 根构建，产物在 native/target/<triple>/<profile>/。
    (cd "$NATIVE_DIR" && cargo build -p llcore --"$PROFILE" --target "$target")
    mkdir -p "$LIBS_DIR/$target"
    cp "$NATIVE_DIR/target/$target/$PROFILE/libllcore.a" \
       "$LIBS_DIR/$target/libllcore.a"
    echo "    -> Libs/$target/libllcore.a"
  done
}

build_xcframework() {
  build_core
  require xcodebuild "打 XCFramework 需要 Xcode。"
  # 头文件目录：只放 llcore.h 一份，与仓库内唯一契约头保持同步。
  local headers="$LIBS_DIR/headers"
  mkdir -p "$headers"
  cp "$NATIVE_DIR/llcore/include/llcore.h" "$headers/llcore.h"
  # macOS 双架构先 lipo 成 universal 再进 XCFramework；
  # iOS 真机与模拟器同为 arm64 不能 lipo，靠 XCFramework 分片区分。
  mkdir -p "$LIBS_DIR/universal-apple-darwin"
  lipo -create \
    "$LIBS_DIR/aarch64-apple-darwin/libllcore.a" \
    "$LIBS_DIR/x86_64-apple-darwin/libllcore.a" \
    -output "$LIBS_DIR/universal-apple-darwin/libllcore.a"
  rm -rf "$LIBS_DIR/llcore.xcframework"
  xcodebuild -create-xcframework \
    -library "$LIBS_DIR/aarch64-apple-ios/libllcore.a" -headers "$headers" \
    -library "$LIBS_DIR/aarch64-apple-ios-sim/libllcore.a" -headers "$headers" \
    -library "$LIBS_DIR/universal-apple-darwin/libllcore.a" -headers "$headers" \
    -output "$LIBS_DIR/llcore.xcframework"
  echo "==> 已生成 Libs/llcore.xcframework，拖入 Xcode App target 的"
  echo "    Frameworks, Libraries, and Embedded Content（Do Not Embed，静态库）。"
}

host_triple() {
  case "$(uname -m)" in
    arm64) echo "aarch64-apple-darwin" ;;
    x86_64) echo "x86_64-apple-darwin" ;;
    *) die "未知主机架构 $(uname -m)" ;;
  esac
}

build_mac() {
  build_core
  require swift "请先装 Xcode（自带 Swift 工具链）。"
  # SPM systemLibrary 只声明库名，搜索路径靠 LIBRARY_PATH 传给链接器。
  LIBRARY_PATH="$LIBS_DIR/$(host_triple)" swift build
  echo "==> swift build 完成。预览三栏骨架："
  echo "    LIBRARY_PATH=\"$LIBS_DIR/$(host_triple)\" swift run LittleLawApp"
}

run_test() {
  build_core
  require swift "请先装 Xcode（自带 Swift 工具链）。"
  LIBRARY_PATH="$LIBS_DIR/$(host_triple)" swift test
}

print_ios_steps() {
  cat <<'EOF'
iOS 真机构建（骨架阶段无 .xcodeproj，需在 Xcode 手工建工程，详见 README）：
  1. ./build.sh xcframework
  2. Xcode 新建 iOS App 工程（SwiftUI 生命周期），部署目标 iOS 17。
  3. 把本目录作为本地 Swift Package 加入工程，App target 依赖 LittleLawUI。
  4. 把 Libs/llcore.xcframework 加入 App target（静态库 Do Not Embed）。
  5. App 入口复用 Sources/LittleLawApp/LittleLawApp.swift。
  6. 新建 Broadcast Upload Extension target，加入
     Sources/LittleLawBroadcast/SampleHandler.swift，
     Info.plist 参考 Support/BroadcastExtension-Info.plist。
  7. 主 App 与扩展配同一 App Group（Support/LittleLaw.entitlements 模板），
     Info.plist 加 NSLocalNetworkUsageDescription（本地网络权限说明）。
  8. 真机签名运行；组播 entitlement 未批前局域网发现可能失败，见 README。
EOF
}

case "${1:-}" in
  core) build_core ;;
  xcframework) build_xcframework ;;
  mac) build_mac ;;
  test) run_test ;;
  ios) print_ios_steps ;;
  *)
    echo "用法：$0 {core|xcframework|mac|test|ios}" >&2
    exit 2
    ;;
esac
