#!/usr/bin/env bash
# 把现版图标 base64 源解码为 Qt 壳图标:
#   resources/icon.png      (Linux/窗口图标,linux/icon.png.b64)
#   resources/app_icon.ico  (Windows exe 图标,windows/.../app_icon.ico.b64)
# 仓库只放 .b64 文本,二进制是生成物(.gitignore 忽略)。
# CMake 配置时若缺失会自动调用本脚本;手动亦可。
set -euo pipefail
cd "$(dirname "$0")"
SRC="../../app/tool/icon_assets"
mkdir -p resources
decode_one() {
  local b64="$1" dst="$2"
  [ -f "$b64" ] || { echo "找不到图标源 $b64" >&2; exit 1; }
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import base64,sys; open(sys.argv[2],"wb").write(base64.b64decode(open(sys.argv[1]).read()))' "$b64" "$dst"
  else
    base64 -d "$b64" > "$dst"
  fi
  echo "decode_icons: $dst"
}
decode_one "$SRC/linux/icon.png.b64" "resources/icon.png"
decode_one "$SRC/windows/runner/resources/app_icon.ico.b64" "resources/app_icon.ico"
