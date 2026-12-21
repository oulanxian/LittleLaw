#!/usr/bin/env bash
# LittleLaw Apple 未签名打包:iOS unsigned IPA + macOS .app zip。
#
# 用法:
#   bash package.sh ios   # dist/LittleLaw-unsigned.ipa
#   bash package.sh mac   # dist/LittleLaw-macOS-unsigned.zip +
#                         # dist/LittleLaw-<版本>-macOS.dmg(拖拽安装,
#                         # 内含 Applications 快捷方式);dmg 同时打进
#                         # zip 根目录,CI artifact 只上传 zip 时
#                         # 发版侧可提取 dmg 直发 Release,不套 zip。
#   bash package.sh dmg   # 同 mac(已同时产 dmg + zip)
#   bash package.sh all   # ios + mac
#
# 前置:Mac + Xcode + XcodeGen(brew install xcodegen)+ Rust 工具链。
# Libs/<triple>/libllcore.a 或 libllwebrtc.a 缺失时自动先跑
# ./build.sh xcframework(交叉编译 llcore+llwebrtc 四个 Apple
# target + lipo universal + 两个 XCFramework)。
#
# 签名边界(如实):
#   - IPA 未签名,不能直接装真机/TestFlight/上架;需用 AltStore /
#     Sideloadly 等以自己的 Apple ID 重签后安装(免费账号 7 天过期),
#     或在 Xcode 里选 Team 正式签名。重签会剥掉 App Group/组播
#     entitlements,Broadcast 扩展与局域网组播发现可能受限。
#   - macOS .app 只做 ad-hoc 签名(codesign --sign -):Apple Silicon
#     上未签名二进制无法执行,ad-hoc 是能跑的最低限度;未公证,
#     浏览器下载后首次打开需右键「打开」或 xattr -dr
#     com.apple.quarantine LittleLaw.app。dmg 同理未签名未公证,
#     打开 dmg 本身也可能被 Gatekeeper 拦,右键「打开」放行。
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
     || [ ! -f "$APPLE_DIR/Libs/universal-apple-darwin/libllcore.a" ] \
     || [ ! -f "$APPLE_DIR/Libs/aarch64-apple-ios/libllwebrtc.a" ] \
     || [ ! -f "$APPLE_DIR/Libs/universal-apple-darwin/libllwebrtc.a" ]; then
    echo "==> Libs/ 缺 libllcore.a/libllwebrtc.a,先跑 build.sh xcframework"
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
  # 同时产 dmg 并与 .app 一起打进 zip(保持原 zip 名与根布局:
  # LittleLaw.app/ + LittleLaw-<版本>-macOS.dmg)。CI 只上传
  # 该 zip 时,发版侧提取 dmg 即可直发 Release。
  local version dmg zip_staging
  version="$(app_version)"
  [ -n "$version" ] || die "从 App/project.yml 读不到 MARKETING_VERSION"
  dmg="$DIST_DIR/LittleLaw-$version-macOS.dmg"
  make_dmg "$app" "$dmg" "$version"
  zip_staging="$BUILD_DIR/zip-staging"
  rm -rf "$zip_staging" "$DIST_DIR/LittleLaw-macOS-unsigned.zip"
  mkdir -p "$zip_staging"
  ditto "$app" "$zip_staging/LittleLaw.app"
  cp "$dmg" "$zip_staging/"
  ditto -c -k "$zip_staging" "$DIST_DIR/LittleLaw-macOS-unsigned.zip"
  echo "==> zip 内容校验(LittleLaw.app 与 dmg 须在包内)"
  unzip -l "$DIST_DIR/LittleLaw-macOS-unsigned.zip" \
    | grep -q "LittleLaw-$version-macOS.dmg" \
    || die "zip 内缺 LittleLaw-$version-macOS.dmg"
  unzip -l "$DIST_DIR/LittleLaw-macOS-unsigned.zip" \
    | grep -q "LittleLaw.app/Contents/MacOS/" \
    || die "zip 内缺 LittleLaw.app/Contents/MacOS/"
  ls -lh "$DIST_DIR/LittleLaw-macOS-unsigned.zip" "$dmg"
}

# 版本单点:App/project.yml 的 MARKETING_VERSION(四端定版 3.0.0)。
app_version() {
  sed -n 's/.*MARKETING_VERSION: *"\([0-9][0-9.]*\)".*/\1/p' \
    "$APPLE_DIR/App/project.yml" | head -1
}

# make_dmg <app> <dmg 输出路径> <版本>:hdiutil 打拖拽安装 dmg。
make_dmg() {
  require hdiutil "hdiutil 是 macOS 自带工具,本脚本只能在 Mac 上打 dmg。"
  local app="$1" dmg="$2" version="$3" staging
  [ -d "$app" ] || die "找不到 macOS 构建产物 $app"
  staging="$BUILD_DIR/dmg-staging"
  rm -rf "$staging" "$dmg"
  mkdir -p "$staging"
  ditto "$app" "$staging/LittleLaw.app"
  # 拖拽安装目标:Applications 快捷方式与 .app 并排。
  ln -s /Applications "$staging/Applications"
  echo "==> hdiutil create $dmg"
  hdiutil create \
    -volname "LittleLaw $version" \
    -srcfolder "$staging" \
    -ov -format UDZO \
    "$dmg"
  # 校验:dmg 可挂载且内含 LittleLaw.app 与 Applications 链接。
  local mount_point
  mount_point="$(mktemp -d)"
  hdiutil attach "$dmg" -mountpoint "$mount_point" -nobrowse -quiet \
    || die "dmg 挂载校验失败:$dmg"
  if [ ! -d "$mount_point/LittleLaw.app" ] \
     || [ ! -L "$mount_point/Applications" ]; then
    hdiutil detach "$mount_point" -quiet || true
    die "dmg 内缺 LittleLaw.app 或 Applications 快捷方式"
  fi
  hdiutil detach "$mount_point" -quiet
  rmdir "$mount_point" 2>/dev/null || true
  ls -lh "$dmg"
}

# mac 已同时产 dmg + zip,dmg 子命令保留为别名(旧 CI/文档兼容)。
build_dmg() { build_mac; }

case "${1:-}" in
  ios) build_ios ;;
  mac) build_mac ;;
  dmg) build_dmg ;;
  all) build_ios; build_mac ;;  # mac 同时产 dmg + zip
  *)
    echo "用法:$0 {ios|mac|dmg|all}" >&2
    exit 2
    ;;
esac

echo "==> 产物校验和"
(cd "$DIST_DIR" && shasum -a 256 LittleLaw-unsigned.ipa \
  LittleLaw-macOS-unsigned.zip LittleLaw-*-macOS.dmg 2>/dev/null || true)
