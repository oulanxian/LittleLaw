#!/usr/bin/env bash
# LittleLaw Apple 壳构建脚本。
#
# 未验证声明：编写环境无 Xcode/Swift/cargo，本脚本从未成功跑完过。
# 它把「应该执行的命令」按顺序写清并做工具存在性检查，
# 首次在 Mac 上跑时逐段看报错修正，不要假设一次通过。
#
# 用法：
#   ./build.sh core         # cargo 交叉编译 llcore+llwebrtc 四个
#                           # Apple target，产物拷到 Libs/<triple>/
#                           # libllcore.a 与 libllwebrtc.a
#   ./build.sh xcframework  # core + 打 Libs/llcore.xcframework 与
#                           # Libs/llwebrtc.xcframework（供 Xcode 嵌入）
#   ./build.sh mac          # core + swift build（macOS 骨架预览）
#   ./build.sh test         # core + swift test
#   ./build.sh ios          # 打印 Xcode 真机步骤（无 .xcodeproj，不能自动构建）
set -euo pipefail
# CI 可观测性:失败时 annotation 明示行号/命令,不再只剩 exit 1。
trap 'echo "::error::build.sh 第 $LINENO 行失败: $BASH_COMMAND" >&2' ERR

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
    echo "==> cargo build -p llwebrtc --$PROFILE --target $target"
    # llwebrtc 须产出 staticlib（crate-type 含 "staticlib"，
    # 头文件 llwebrtc/include/llrtc.h）；若只有 .rlib，
    # 说明 llwebrtc 的 C ABI 产物配置未就绪，下方 cp 会
    # 如实失败，不要拿 .rlib 冒充 .a 给链接器。
    (cd "$NATIVE_DIR" && cargo build -p llwebrtc --"$PROFILE" --target "$target")
    mkdir -p "$LIBS_DIR/$target"
    cp "$NATIVE_DIR/target/$target/$PROFILE/libllcore.a" \
       "$LIBS_DIR/$target/libllcore.a"
    echo "    -> Libs/$target/libllcore.a"
    cp "$NATIVE_DIR/target/$target/$PROFILE/libllwebrtc.a" \
       "$LIBS_DIR/$target/libllwebrtc.a"
    echo "    -> Libs/$target/libllwebrtc.a"
    # 单库链接前提:libllwebrtc.a 须含 Swift 调用的 llcore
    # 入口(llwebrtc 符号锚点保留,见 llwebrtc/src/ffi.rs)。缺失时
    # 明示,不让链接期只剩 exit 1。
    for symbol in _llcore_abi_version _llcore_engine_create \
        _llcore_engine_close _llcore_engine_call \
        _llcore_oob_encode _llcore_oob_decode _llcore_qr_split \
        _llcore_qr_parse_frame _llcore_qr_reassemble \
        _llrtc_peer_create; do
      if ! nm -gU "$LIBS_DIR/$target/libllwebrtc.a" 2>/dev/null \
          | grep -q " $symbol$"; then
        # nm 对 LTO bitcode 成员可能查不到符号,不在此误杀;
        # 真缺失由下方 swift build 探针 undefined symbol 明示。
        echo "::warning::$target libllwebrtc.a nm 未见 $symbol(可能为 bitcode 成员)" >&2
      fi
    done
  done
}

build_xcframework() {
  build_core
  require xcodebuild "打 XCFramework 需要 Xcode。"
  # 头文件目录：llcore.h / llrtc.h 各一份，与仓库内
  # 唯一契约头保持同步（两个 XCFramework 分开打，
  # 头文件目录也分开，避免模块名串扰）。
  local headers="$LIBS_DIR/headers"
  mkdir -p "$headers"
  cp "$NATIVE_DIR/llcore/include/llcore.h" "$headers/llcore.h"
  local rtc_headers="$LIBS_DIR/headers-llwebrtc"
  mkdir -p "$rtc_headers"
  cp "$NATIVE_DIR/llwebrtc/include/llrtc.h" "$rtc_headers/llrtc.h"
  # macOS 双架构先 lipo 成 universal 再进 XCFramework；
  # iOS 真机与模拟器同为 arm64 不能 lipo，靠 XCFramework 分片区分。
  mkdir -p "$LIBS_DIR/universal-apple-darwin"
  lipo -create \
    "$LIBS_DIR/aarch64-apple-darwin/libllcore.a" \
    "$LIBS_DIR/x86_64-apple-darwin/libllcore.a" \
    -output "$LIBS_DIR/universal-apple-darwin/libllcore.a"
  lipo -create \
    "$LIBS_DIR/aarch64-apple-darwin/libllwebrtc.a" \
    "$LIBS_DIR/x86_64-apple-darwin/libllwebrtc.a" \
    -output "$LIBS_DIR/universal-apple-darwin/libllwebrtc.a"
  rm -rf "$LIBS_DIR/llcore.xcframework"
  xcodebuild -create-xcframework \
    -library "$LIBS_DIR/aarch64-apple-ios/libllcore.a" -headers "$headers" \
    -library "$LIBS_DIR/aarch64-apple-ios-sim/libllcore.a" -headers "$headers" \
    -library "$LIBS_DIR/universal-apple-darwin/libllcore.a" -headers "$headers" \
    -output "$LIBS_DIR/llcore.xcframework"
  rm -rf "$LIBS_DIR/llwebrtc.xcframework"
  xcodebuild -create-xcframework \
    -library "$LIBS_DIR/aarch64-apple-ios/libllwebrtc.a" -headers "$rtc_headers" \
    -library "$LIBS_DIR/aarch64-apple-ios-sim/libllwebrtc.a" -headers "$rtc_headers" \
    -library "$LIBS_DIR/universal-apple-darwin/libllwebrtc.a" -headers "$rtc_headers" \
    -output "$LIBS_DIR/llwebrtc.xcframework"
  echo "==> 已生成 Libs/llcore.xcframework 与 Libs/llwebrtc.xcframework，"
  echo "    拖入 Xcode App target 的 Frameworks, Libraries, and"
  echo "    Embedded Content（Do Not Embed，静态库）。工程化构建"
  echo "    （project.yml）走 LIBRARY_SEARCH_PATHS 直链 Libs/<triple>。"
  # CI 可观测探针:workflow 的 swift build 步失败只剩 exit 1
  # annotation,这里先跑一遍并把首批 error 行发 ::error::。
  if command -v swift >/dev/null 2>&1; then
    echo "==> swift build 探针(host triple)"
    if ! LIBRARY_PATH="$LIBS_DIR/$(host_triple)" swift build > /tmp/ll-swift-build.log 2>&1; then
      # annotation 只发真错误行(排除 ld warning 占位):
      # 编译 error、duplicate/undefined 符号及其上下文。
      grep -v "ld: warning:" /tmp/ll-swift-build.log \
        | grep -E "error:|duplicate symbol|Undefined symbols|symbol\(s\) not found|ld: " \
        | head -10 \
        | while IFS= read -r line; do echo "::error::swift build: $line" >&2; done
      tail -40 /tmp/ll-swift-build.log >&2
      exit 1
    fi
    echo "    swift build 探针通过"
  fi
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
iOS/macOS 打包（工程由 App/project.yml 经 XcodeGen 生成，不手工建）：
  1. brew install xcodegen
  2. bash package.sh all
     # 自动补跑 ./build.sh xcframework、生成 App/LittleLaw.xcodeproj、
     # 未签名构建，产出 dist/LittleLaw-unsigned.ipa 与
     # dist/LittleLaw-macOS-unsigned.zip（mac 仅 ad-hoc 签名）。
  3. IPA 需 AltStore/Sideloadly 重签或 Xcode 选 Team 正式签名才能装真机；
     正式签名时补 entitlements（Support/LittleLaw.entitlements 模板，
     组播需 Apple 批准，未批前局域网发现可能失败，见 README）。
  4. 在 Xcode 里调试：cd App && xcodegen generate && open LittleLaw.xcodeproj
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
