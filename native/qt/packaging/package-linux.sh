#!/usr/bin/env bash
# LittleLaw Linux 打包:tar.gz(内含 install.sh/uninstall.sh)+ 可选 .deb。
#
# 用法:
#   bash package-linux.sh <staging_dir> [out_dir]
# staging_dir 是 cmake --install 的产物目录,布局:
#   <staging>/bin/littlelaw-qt
#   <staging>/lib/libllcore.so
#   <staging>/lib/libllwebrtc.so(可选,存在才随包)
# 例(CI qt-linux 同法):
#   cmake --install build/qt --prefix staging/littlelaw-qt-linux-x86_64
#   bash native/qt/packaging/package-linux.sh \
#     staging/littlelaw-qt-linux-x86_64 dist
#
# 产物(out_dir,默认当前目录):
#   LittleLaw-3.0.0-linux-x86_64.tar.gz
#     解压后 ./install.sh 装到 ~/.local(免 root)或
#     sudo ./install.sh --prefix /usr/local;./uninstall.sh 卸载。
#   LittleLaw_3.0.0_amd64.deb(仅当 dpkg-deb 可用时;装到 /opt/littlelaw,
#     /usr/bin/littlelaw-qt 软链 + 桌面入口,apt remove 卸载)
#
# 依赖边界(如实):不内嵌 Qt 运行时,需系统 Qt6 Widgets
# (Ubuntu 24.04:sudo apt install libqt6widgets6t64;deb 已声明
# Depends)。glibc 不低于构建机(Ubuntu 24.04)。AppImage 内嵌 Qt
# 是后续事项,本脚本不假装开箱即跑。
# 版本从 ../CMakeLists.txt 的 project(... VERSION x.y.z) 读取,
# 与四端定版单点一致;读不到直接失败,不写死兜底。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
QT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

die() { echo "错误:$*" >&2; exit 1; }

STAGING="${1:-}"
OUT_DIR="${2:-$PWD}"
[ -n "$STAGING" ] || die "用法:$0 <staging_dir> [out_dir]"
[ -x "$STAGING/bin/littlelaw-qt" ] \
  || die "staging 缺可执行 bin/littlelaw-qt:$STAGING(先 cmake --install)"
[ -f "$STAGING/lib/libllcore.so" ] \
  || die "staging 缺 lib/libllcore.so:$STAGING(cmake install 规则应随包复制内核库)"

VERSION="$(sed -n 's/^project(littlelaw-qt VERSION \([0-9][0-9.]*\).*/\1/p' \
  "$QT_DIR/CMakeLists.txt" | head -1)"
[ -n "$VERSION" ] || die "从 $QT_DIR/CMakeLists.txt 读不到 project VERSION"
echo "==> LittleLaw $VERSION Linux 打包(staging=$STAGING)"

# 图标:resources/icon.png 是生成物,缺失先解码。
if [ ! -f "$QT_DIR/resources/icon.png" ]; then
  bash "$QT_DIR/decode_icons.sh" || true
fi

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

PKG_NAME="LittleLaw-$VERSION-linux-x86_64"
PKG="$WORK/$PKG_NAME"
mkdir -p "$PKG/bin" "$PKG/lib"
cp "$STAGING/bin/littlelaw-qt" "$PKG/bin/"
cp "$STAGING/lib/libllcore.so" "$PKG/lib/"
[ -f "$STAGING/lib/libllwebrtc.so" ] \
  && cp "$STAGING/lib/libllwebrtc.so" "$PKG/lib/" || true
[ -f "$QT_DIR/resources/icon.png" ] \
  && cp "$QT_DIR/resources/icon.png" "$PKG/littlelaw.png" || true

cat > "$PKG/littlelaw.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=LittleLaw
Comment=局域网优先 · 中继兜底 · 端到端加密通讯
Exec=@PREFIX@/bin/littlelaw-qt
Icon=@PREFIX@/share/icons/hicolor/256x256/apps/littlelaw.png
Terminal=false
Categories=Network;InstantMessaging;
StartupWMClass=littlelaw-qt
EOF

cat > "$PKG/install.sh" <<'EOF'
#!/usr/bin/env bash
# LittleLaw 安装:默认装到 ~/.local(免 root),--prefix 可改。
#   ./install.sh                      # ~/.local
#   sudo ./install.sh --prefix /usr/local
set -euo pipefail
cd "$(dirname "$0")"
PREFIX="$HOME/.local"
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --prefix=*) PREFIX="${1#--prefix=}"; shift ;;
    *) echo "未知参数:$1(只支持 --prefix <dir>)" >&2; exit 2 ;;
  esac
done
# INSTALL_RPATH 是 $ORIGIN/../lib,bin/ 与 lib/ 必须同级,整棵拷。
mkdir -p "$PREFIX/bin" "$PREFIX/lib" \
  "$PREFIX/share/applications" \
  "$PREFIX/share/icons/hicolor/256x256/apps"
install -m 0755 bin/littlelaw-qt "$PREFIX/bin/littlelaw-qt"
install -m 0644 lib/libllcore.so "$PREFIX/lib/libllcore.so"
[ -f lib/libllwebrtc.so ] && install -m 0644 lib/libllwebrtc.so \
  "$PREFIX/lib/libllwebrtc.so" || true
[ -f littlelaw.png ] && install -m 0644 littlelaw.png \
  "$PREFIX/share/icons/hicolor/256x256/apps/littlelaw.png" || true
sed "s|@PREFIX@|$PREFIX|g" littlelaw.desktop \
  > "$PREFIX/share/applications/littlelaw.desktop"
command -v update-desktop-database >/dev/null 2>&1 \
  && update-desktop-database "$PREFIX/share/applications" 2>/dev/null || true
echo "已安装到 $PREFIX"
echo "运行:$PREFIX/bin/littlelaw-qt(确保 $PREFIX/bin 在 PATH 里,或从应用菜单启动)"
echo "依赖:系统 Qt6 Widgets 运行时(Ubuntu 24.04:sudo apt install libqt6widgets6t64)"
echo "卸载:./uninstall.sh --prefix $PREFIX"
EOF

cat > "$PKG/uninstall.sh" <<'EOF'
#!/usr/bin/env bash
# LittleLaw 卸载:只删程序文件与桌面入口,不删用户数据
# (~/.local/share/LittleLaw 下的身份/消息库,重装可延续)。
set -euo pipefail
PREFIX="$HOME/.local"
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --prefix=*) PREFIX="${1#--prefix=}"; shift ;;
    *) echo "未知参数:$1(只支持 --prefix <dir>)" >&2; exit 2 ;;
  esac
done
rm -f "$PREFIX/bin/littlelaw-qt" \
      "$PREFIX/lib/libllcore.so" \
      "$PREFIX/lib/libllwebrtc.so" \
      "$PREFIX/share/applications/littlelaw.desktop" \
      "$PREFIX/share/icons/hicolor/256x256/apps/littlelaw.png"
command -v update-desktop-database >/dev/null 2>&1 \
  && update-desktop-database "$PREFIX/share/applications" 2>/dev/null || true
echo "已卸载(用户数据保留在 ~/.local/share/LittleLaw)"
EOF
chmod +x "$PKG/install.sh" "$PKG/uninstall.sh"

cat > "$PKG/README.txt" <<EOF
LittleLaw $VERSION(Qt 桌面壳,Linux x86_64)

安装(免 root,装到 ~/.local):
  ./install.sh
或系统级:
  sudo ./install.sh --prefix /usr/local
也可以不安装直接跑:./bin/littlelaw-qt

依赖:Qt6 Widgets 运行时(本包不内嵌 Qt)。
  Ubuntu 24.04:sudo apt install libqt6widgets6t64
  其他发行版:装对应 Qt6 Widgets 包(libQt6Widgets.so.6)。
系统:glibc 不低于 Ubuntu 24.04。
数据目录:默认 ~/.local/share/LittleLaw/LittleLaw,
  可用 --data-dir 指定;--demo 为演示数据。
卸载:./uninstall.sh(用户数据保留)。
EOF

tar -czf "$OUT_DIR/$PKG_NAME.tar.gz" -C "$WORK" "$PKG_NAME"
echo "==> $OUT_DIR/$PKG_NAME.tar.gz"
ls -lh "$OUT_DIR/$PKG_NAME.tar.gz"

# ---- 可选 .deb(dpkg-deb 可用时)----
if command -v dpkg-deb >/dev/null 2>&1; then
  DEB_ROOT="$WORK/deb"
  mkdir -p "$DEB_ROOT/DEBIAN" \
    "$DEB_ROOT/opt/littlelaw/bin" "$DEB_ROOT/opt/littlelaw/lib" \
    "$DEB_ROOT/usr/bin" "$DEB_ROOT/usr/share/applications" \
    "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps"
  install -m 0755 "$STAGING/bin/littlelaw-qt" "$DEB_ROOT/opt/littlelaw/bin/"
  install -m 0644 "$STAGING/lib/libllcore.so" "$DEB_ROOT/opt/littlelaw/lib/"
  [ -f "$STAGING/lib/libllwebrtc.so" ] && install -m 0644 \
    "$STAGING/lib/libllwebrtc.so" "$DEB_ROOT/opt/littlelaw/lib/" || true
  [ -f "$QT_DIR/resources/icon.png" ] && install -m 0644 \
    "$QT_DIR/resources/icon.png" \
    "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps/littlelaw.png" || true
  ln -s /opt/littlelaw/bin/littlelaw-qt "$DEB_ROOT/usr/bin/littlelaw-qt"
  sed "s|@PREFIX@|/opt/littlelaw|g; s|Icon=.*|Icon=littlelaw|" \
    "$PKG/littlelaw.desktop" \
    > "$DEB_ROOT/usr/share/applications/littlelaw.desktop"
  # mktemp 目录权限 0700/0770,dpkg-deb 要求 control 目录 0755~0775。
  find "$DEB_ROOT" -type d -exec chmod 0755 {} +
  INSTALLED_KB="$(du -sk "$DEB_ROOT" | cut -f1)"
  cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: littlelaw
Version: $VERSION
Section: net
Priority: optional
Architecture: amd64
Depends: libqt6widgets6t64 | libqt6widgets6, libc6 (>= 2.39)
Installed-Size: $INSTALLED_KB
Maintainer: LittleLaw
Description: LittleLaw 局域网优先端到端加密通讯(Qt 桌面壳)
 Rust 共用内核 + Qt 原生壳;局域网直连优先,公网中继兜底,
 消息与文件端到端加密,数据只存在自己的设备上。
EOF
  dpkg-deb --build --root-owner-group "$DEB_ROOT" \
    "$OUT_DIR/LittleLaw_${VERSION}_amd64.deb" >/dev/null
  echo "==> $OUT_DIR/LittleLaw_${VERSION}_amd64.deb"
  ls -lh "$OUT_DIR/LittleLaw_${VERSION}_amd64.deb"
else
  echo "==> 无 dpkg-deb,跳过 .deb(只出 tar.gz)"
fi

echo "==> 校验和"
(cd "$OUT_DIR" && sha256sum "$PKG_NAME.tar.gz" \
  "LittleLaw_${VERSION}_amd64.deb" 2>/dev/null || true)
