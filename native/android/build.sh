#!/usr/bin/env bash
# LittleLaw Android 原生壳构建:
#   1) cargo-ndk 构建 Rust 内核 libllcore.so 与 WebRTC
#      libllwebrtc.so -> app/src/main/jniLibs/<abi>/
#   2) gradlew assembleDebug(JNI 桥 llcore_jni 由 CMake 链接预编译 .so)
#
# 用法:
#   ./build.sh              # 内核 + APK
#   ./build.sh --core-only  # 只构建 libllcore.so
#   ./build.sh --skip-core  # 只打 APK(复用已有 .so)
#
# 前置:JDK 17、Android SDK(platform 35)+ NDK、cargo + cargo-ndk
#   (cargo install cargo-ndk)、rustup target add
#   aarch64-linux-android armv7-linux-androideabi x86_64-linux-android。
# 缺什么就明确报什么,不假装构建成功。
set -euo pipefail

cd "$(dirname "$0")"
ANDROID_DIR="$(pwd)"
LLCORE_DIR="$ANDROID_DIR/../llcore"
LLWEBRTC_DIR="$ANDROID_DIR/../llwebrtc"
JNILIBS_DIR="$ANDROID_DIR/app/src/main/jniLibs"

MODE="all"
case "${1:-}" in
  --core-only) MODE="core" ;;
  --skip-core) MODE="apk" ;;
  "") ;;
  *) echo "未知参数:$1(可用 --core-only / --skip-core)" >&2; exit 2 ;;
esac

fail() { echo "构建中止:$1" >&2; exit 1; }

check_java() {
  command -v java >/dev/null 2>&1 || fail "未找到 java。需要 JDK 17(AGP 8.7 要求),装好后重跑。"
  local version
  version="$(java -version 2>&1 | head -n 1)"
  echo "java: $version"
}

check_android_sdk() {
  local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  [ -n "$sdk" ] || fail "未设置 ANDROID_HOME(或 ANDROID_SDK_ROOT)。指向 Android SDK 目录后重跑。"
  [ -d "$sdk/platforms/android-35" ] || fail "缺少 SDK platform android-35($sdk/platforms/android-35)。用 sdkmanager 'platforms;android-35' 安装。"
  if [ -z "${ANDROID_NDK_HOME:-}" ] && ! ls -d "$sdk"/ndk/* >/dev/null 2>&1; then
    fail "未找到 NDK($sdk/ndk 下为空且未设 ANDROID_NDK_HOME)。用 sdkmanager 'ndk;27.0.12077973' 安装。"
  fi
  # local.properties 供 Gradle 定位 SDK(已 gitignore)。
  if [ ! -f local.properties ]; then
    echo "sdk.dir=$sdk" > local.properties
    echo "已生成 local.properties(sdk.dir=$sdk)"
  fi
}

build_core() {
  command -v cargo >/dev/null 2>&1 || fail "未找到 cargo。先装 Rust 工具链(rustup)。"
  cargo ndk --version >/dev/null 2>&1 || fail "未找到 cargo-ndk。执行 cargo install cargo-ndk 后重跑。"
  local targets="aarch64-linux-android armv7-linux-androideabi x86_64-linux-android"
  for target in $targets; do
    rustup target list --installed 2>/dev/null | grep -qx "$target" \
      || fail "缺 Rust target $target。执行 rustup target add $target 后重跑。"
  done
  # --platform 26 与 minSdk 对齐写死,不靠 cargo-ndk 默认值
  # (默认若高于真机 API,加载时报符号缺失而非缺库)。
  # RUSTFLAGS 给 cdylib 打 SONAME:Rust 产物默认无 SONAME,
  # 链接它的 llcore_jni 会把构建机绝对路径写进 DT_NEEDED,
  # APK 内有 .so 真机也 dlopen 失败(code=-100 实测根因);
  # CMake 侧另用 -l:libllcore.so 双保险。llwebrtc 同理。
  # 顺序与 SONAME 污染(实测):llwebrtc 依赖 llcore/
  # llcrypto 且三者 crate-type 都含 cdylib,cargo-ndk 把
  # 依赖 cdylib 一并拷进 jniLibs;而 -C link-arg 的
  # SONAME 不进 cargo 指纹,换 RUSTFLAGS 重跑时 cargo
  # 判 fresh 不重链,cargo-ndk 拷出的是上次构建的变体
  # ——libllcore.so 的 SONAME 会变成 libllwebrtc.so
  # (三 ABI 全中,下方校验中止;带缓存的 CI 同样中招)。
  # 对策:先建 llwebrtc,再删 llcore 的 cdylib 产物
  # 强制重链后建 llcore,保证最后落盘的 libllcore.so
  # SONAME 正确;libllwebrtc.so 只在第一步产出、不被
  # 第二步触碰。libllcrypto.so 无人加载(llcore/
  # llwebrtc 均静态链入其 rlib,DT_NEEDED 无它),删掉
  # 防错 SONAME 的杂库进 APK。
  echo "== cargo-ndk 构建 libllwebrtc.so(arm64-v8a/armeabi-v7a/x86_64)=="
  (cd "$LLWEBRTC_DIR" && \
    RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-soname,libllwebrtc.so" \
    cargo ndk \
      --platform 26 \
      -t arm64-v8a -t armeabi-v7a -t x86_64 \
      -o "$JNILIBS_DIR" \
      build --release)
  local target_dir="${CARGO_TARGET_DIR:-$ANDROID_DIR/../target}"
  for triple in aarch64-linux-android armv7-linux-androideabi \
      x86_64-linux-android; do
    rm -f "$target_dir/$triple/release/libllcore.so" \
      "$target_dir/$triple/release/deps/"libllcore-*.so \
      "$target_dir/$triple/release/build/llcore/"*/out/libllcore.so
  done
  echo "== cargo-ndk 构建 libllcore.so(arm64-v8a/armeabi-v7a/x86_64)=="
  (cd "$LLCORE_DIR" && \
    RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-soname,libllcore.so" \
    cargo ndk \
      --platform 26 \
      -t arm64-v8a -t armeabi-v7a -t x86_64 \
      -o "$JNILIBS_DIR" \
      build --release)
  for abi in arm64-v8a armeabi-v7a x86_64; do
    rm -f "$JNILIBS_DIR/$abi/libllcrypto.so"
  done
  # 校验每个 ABI 产物存在且 SONAME 正确;readelf 取 NDK 自带
  # llvm-readelf(或系统 readelf),都缺时只警告不假装验过。
  local readelf=""
  local ndk="${ANDROID_NDK_HOME:-}"
  if [ -n "$ndk" ] && [ -x "$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf" ]; then
    readelf="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf"
  elif [ -n "$ndk" ] && [ -x "$ndk/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-readelf" ]; then
    readelf="$ndk/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-readelf"
  elif command -v readelf >/dev/null 2>&1; then
    readelf="readelf"
  fi
  for abi in arm64-v8a armeabi-v7a x86_64; do
    for lib in libllcore.so libllwebrtc.so; do
      [ -f "$JNILIBS_DIR/$abi/$lib" ] \
        || fail "cargo-ndk 未产出 $JNILIBS_DIR/$abi/$lib,请看上方 cargo 输出。(libllwebrtc.so 缺失多为 llwebrtc crate 尚无 cdylib crate-type)"
      if [ -n "$readelf" ]; then
        "$readelf" -d "$JNILIBS_DIR/$abi/$lib" 2>/dev/null \
          | grep -q "SONAME.*\[$lib\]" \
          || fail "$abi/$lib 缺 SONAME=$lib(RUSTFLAGS 未生效?),真机将 dlopen 失败,中止。"
      else
        echo "  警告:无 readelf,未校验 $abi/$lib 的 SONAME" >&2
      fi
      echo "  $abi/$lib ($(du -h "$JNILIBS_DIR/$abi/$lib" | cut -f1))"
    done
  done
}

build_apk() {
  if [ ! -x ./gradlew ]; then
    fail "缺 gradlew 包装器(骨架未随仓提交 jar)。在装有 Gradle 的机器上于本目录执行:
  gradle wrapper --gradle-version 8.9
生成后把 gradlew/gradlew.bat/gradle/wrapper/gradle-wrapper.jar 入库,再重跑本脚本。"
  fi
  for abi in arm64-v8a armeabi-v7a x86_64; do
    [ -f "$JNILIBS_DIR/$abi/libllcore.so" ] \
      || fail "缺 $JNILIBS_DIR/$abi/libllcore.so。先跑 ./build.sh --core-only。"
    [ -f "$JNILIBS_DIR/$abi/libllwebrtc.so" ] \
      || echo "  警告:缺 $abi/libllwebrtc.so,WebRTC 将回退 JPEG(先跑 ./build.sh --core-only 产出)" >&2
  done
  # 图标 PNG 是生成物(base64 源解码),打 APK 前先解码。
  bash "$ANDROID_DIR/decode_icons.sh"
  echo "== gradlew assembleDebug =="
  ./gradlew assembleDebug
  echo "APK: app/build/outputs/apk/debug/app-debug.apk"
}

check_android_sdk
case "$MODE" in
  core) build_core ;;
  apk) check_java; build_apk ;;
  all) check_java; build_core; build_apk ;;
esac
echo "完成($MODE)。"
