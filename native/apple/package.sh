#!/usr/bin/env bash
# LittleLaw Apple 未签名打包:iOS unsigned IPA + macOS .app zip。
#
# 用法:
#   bash package.sh ios   # dist/LittleLaw-unsigned.ipa
#   bash package.sh mac   # dist/LittleLaw-macOS-unsigned.zip
#   bash package.sh all   # 两者都打
#
# 前置:Mac + Xcode + XcodeGen(brew install xcodegen)+ Rust 工具链。
# Libs/<triple>/libllcore.a 缺失时自动先跑 ./build.sh xcframework
# (交叉编译 llcore 四个 Apple target + lipo universal + XCFramework)。
#
# 签名边界(如实):
#   - IPA 未签名,不能直接装真机/TestFlight/上架;需用 AltStore /
#     Sideloadly 等以自己的 Apple ID 重签后安装(免费账号 7 天过期),
#     或在 Xcode 里选 Team 正式签名。重签会剥掉 App Group/组播
#     entitlements,Broadcast 扩展与局域网组播发现可能受限。
#   - macOS .app 只做 ad-hoc 签名(codesign --sign -):Apple Silicon
#     上未签名二进制无法执行,ad-hoc 是能跑的最低限度;未公证,
#     浏览器下载后首次打开需右键「打开」或 xattr -dr
#     com.apple.quarantine LittleLaw.app。
#
# 未验证:编写环境无 Xcode/XcodeGen,本脚本只做过 bash -n 静态检查,
# 未真跑。首次在 Mac/CI 上跑时逐段看报错修正。
set -euo pipefail
set -x

cd "$(dirname "$0")"
APPLE_DIR="$PWD"
DIST_DIR="$APPLE_DIR/dist"
BUILD_DIR="$APPLE_DIR/build/package"

die() { echo "::error::$*"; echo "错误:$*" >&2; exit 1; }
require() {
  command -v "$1" >/dev/null 2>&1 || die "找不到 $1。$2"
}

ensure_core() {
  if [ ! -f "$APPLE_DIR/Libs/aarch64-apple-ios/libllcore.a" ] \
     || [ ! -f "$APPLE_DIR/Libs/universal-apple-darwin/libllcore.a" ]; then
    echo "==> Libs/ 缺 libllcore.a,先跑 build.sh xcframework"
    bash "$APPLE_DIR/build.sh" xcframework
  fi
}

generate_project() {
  # 图标 PNG 是生成物(base64 源解码),打包前先解码,
  # 否则 Assets.xcassets 只有 Contents.json、图标丢失。
  bash "$APPLE_DIR/decode_icons.sh"
  require xcodegen "请先 brew install xcodegen。"
  require xcodebuild "请先装 Xcode 并同意许可。"
  echo "==> xcodegen generate(App/project.yml -> App/LittleLaw.xcodeproj)"
  (cd "$APPLE_DIR/App" && xcodegen generate --spec project.yml)
  [ -d "$APPLE_DIR/App/LittleLaw.xcodeproj" ] \
    || die "xcodegen 未生成 App/LittleLaw.xcodeproj"
}

build_ios() {
  ensure_core
  generate_project
  mkdir -p "$DIST_DIR" "$BUILD_DIR"
  echo "==> xcodebuild iOS Release(未签名)"
  xcodebuild build \
    -project "$APPLE_DIR/App/LittleLaw.xcodeproj" \
    -scheme LittleLaw \
    -configuration Release \
    -destination 'generic/platform=iOS' \
    -derivedDataPath "$BUILD_DIR/DerivedData-iOS" \
    CODE_SIGNING_ALLOWED=NO \
    CODE_SIGNING_REQUIRED=NO \
    CODE_SIGN_IDENTITY="" \
    EXPANDED_CODE_SIGN_IDENTITY="" \
    LIBRARY_SEARCH_PATHS="$(inherited) $APPLE_DIR/Libs/aarch64-apple-ios" \
    2>&1 | tee "$DIST_DIR/package-ios.log" || { grep -E "error:|BUILD FAILED" "$DIST_DIR/package-ios.log" | head -20 | while IFS= read -r l; do echo "::error::iOS打包 $l"; done; grep -E "error:|BUILD FAILED" "$DIST_DIR/package-ios.log" | head -40 >&2; tail -n 120 "$DIST_DIR/package-ios.log" >&2; exit 65; }
  local app="$BUILD_DIR/DerivedData-iOS/Build/Products/Release-iphoneos/LittleLaw.app"
  [ -d "$app" ] || die "找不到构建产物 $app"
  [ -x "$app/LittleLaw" ] || die "$app 里没有可执行文件 LittleLaw"
  # 图标必须进包:Assets.car 缺失即失败(防 XcodeGen resources 键
  # 被静默忽略导致无图标包流出,真机实证)。
  [ -f "$app/Assets.car" ] || die "$app 缺 Assets.car,AppIcon 未进包(查 project.yml sources buildPhase)"
  /usr/libexec/PlistBuddy -c "Print :CFBundleIcons" "$app/Info.plist" >/dev/null 2>&1 \
    || die "$app/Info.plist 缺 CFBundleIcons,AppIcon 未生效"
  # IPA = zip(Payload/LittleLaw.app)。ditto --keepParent 保留 Payload 层。
  rm -rf "$BUILD_DIR/Payload" "$DIST_DIR/LittleLaw-unsigned.ipa"
  mkdir -p "$BUILD_DIR/Payload"
  cp -R "$app" "$BUILD_DIR/Payload/"
  ditto -c -k --keepParent "$BUILD_DIR/Payload" \
    "$DIST_DIR/LittleLaw-unsigned.ipa"
  echo "==> IPA 内容校验(Payload/LittleLaw.app/LittleLaw 须在包内)"
  unzip -l "$DIST_DIR/LittleLaw-unsigned.ipa" \
    | grep -q "Payload/LittleLaw.app/LittleLaw" \
    || die "IPA 内缺 Payload/LittleLaw.app/LittleLaw"
  ls -lh "$DIST_DIR/LittleLaw-unsigned.ipa"
}

build_mac() {
  ensure_core
  generate_project
  mkdir -p "$DIST_DIR" "$BUILD_DIR"
  echo "==> xcodebuild macOS Release(未签名,随后 ad-hoc 签名)"
  xcodebuild build \
    -project "$APPLE_DIR/App/LittleLaw.xcodeproj" \
    -scheme LittleLawMac \
    -configuration Release \
    -destination 'generic/platform=macOS' \
    -derivedDataPath "$BUILD_DIR/DerivedData-mac" \
    CODE_SIGNING_ALLOWED=NO \
    CODE_SIGNING_REQUIRED=NO \
    CODE_SIGN_IDENTITY="" \
    EXPANDED_CODE_SIGN_IDENTITY="" \
    LIBRARY_SEARCH_PATHS="$(inherited) $APPLE_DIR/Libs/universal-apple-darwin" \
    2>&1 | tee "$DIST_DIR/package-mac.log" || { grep -E "error:|BUILD FAILED" "$DIST_DIR/package-mac.log" | head -20 | while IFS= read -r l; do echo "::error::mac打包 $l"; done; grep -E "error:|BUILD FAILED" "$DIST_DIR/package-mac.log" | head -40 >&2; tail -n 120 "$DIST_DIR/package-mac.log" >&2; exit 65; }
  # XcodeGen productName 未必改产物目录名(CI 实证产物为
  # LittleLawMac.app),按实际 .app 发现并统一改名 LittleLaw.app。
  local app
  app=$(find "$BUILD_DIR/DerivedData-mac/Build/Products/Release" -maxdepth 1 -name '*.app' | head -1)
  [ -n "$app" ] && [ -d "$app" ] || die "找不到 macOS 构建产物 .app(Release 目录: $(ls "$BUILD_DIR/DerivedData-mac/Build/Products/Release" 2>/dev/null | tr '\n' ' '))"
  if [ "$(basename "$app")" != "LittleLaw.app" ]; then
    rm -rf "$BUILD_DIR/DerivedData-mac/Build/Products/Release/LittleLaw.app"
    mv "$app" "$BUILD_DIR/DerivedData-mac/Build/Products/Release/LittleLaw.app"
    app="$BUILD_DIR/DerivedData-mac/Build/Products/Release/LittleLaw.app"
  fi
  local exe
  exe=$(find "$app/Contents/MacOS" -maxdepth 1 -type f -perm +111 | head -1)
  [ -n "$exe" ] || die "$app 里没有可执行文件 Contents/MacOS/*"
  [ -f "$app/Contents/Resources/Assets.car" ] || [ -f "$app/Contents/Resources/AppIconMac.icns" ] \
    || die "$app 缺 Assets.car/AppIconMac.icns,mac 图标未进包"
  # ad-hoc 签名:Apple Silicon 执行的最低限度,不是开发者签名/公证。
  codesign --force --deep --sign - "$app"
  codesign --verify --deep --strict "$app"
  rm -f "$DIST_DIR/LittleLaw-macOS-unsigned.zip"
  ditto -c -k --keepParent "$app" "$DIST_DIR/LittleLaw-macOS-unsigned.zip"
  ls -lh "$DIST_DIR/LittleLaw-macOS-unsigned.zip"
}

case "${1:-}" in
  ios) build_ios ;;
  mac) build_mac ;;
  all) build_ios; build_mac ;;
  *)
    echo "用法:$0 {ios|mac|all}" >&2
    exit 2
    ;;
esac

echo "==> 产物校验和"
(cd "$DIST_DIR" && shasum -a 256 LittleLaw-unsigned.ipa \
  LittleLaw-macOS-unsigned.zip 2>/dev/null || true)
