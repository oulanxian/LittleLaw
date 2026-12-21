#!/usr/bin/env bash
# 把现版图标 base64 源(app/tool/icon_assets/android/**/*.b64)
# 解码为 mipmap PNG。仓库只放 .b64 文本,二进制 PNG 是
# 生成物(.gitignore 忽略)。build.sh 打 APK 前自动调用;
# 手动:bash native/android/decode_icons.sh
set -euo pipefail
cd "$(dirname "$0")"
SRC="../../app/tool/icon_assets/android/app/src/main/res"
[ -d "$SRC" ] || { echo "找不到图标源 $SRC" >&2; exit 1; }
count=0
for b64 in "$SRC"/mipmap-*/*.png.b64; do
  [ -e "$b64" ] || continue
  rel="${b64#"$SRC"/}"
  dst="app/src/main/res/${rel%.b64}"
  mkdir -p "$(dirname "$dst")"
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import base64,sys; open(sys.argv[2],"wb").write(base64.b64decode(open(sys.argv[1]).read()))' "$b64" "$dst"
  else
    base64 -d "$b64" > "$dst"
  fi
  count=$((count + 1))
done
echo "decode_icons: Android mipmap <- $count 个图标"
[ "$count" -gt 0 ] || { echo "图标源为空" >&2; exit 1; }
