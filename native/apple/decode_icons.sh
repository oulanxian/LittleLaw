#!/usr/bin/env bash
# 把现版图标 base64 源(app/tool/icon_assets/**/*.b64)解码为
# Apple 壳 Assets.xcassets 的 AppIcon(iOS)/AppIconMac(macOS)
# PNG。仓库只放 .b64 文本与 Contents.json,二进制 PNG 是
# 生成物(.gitignore 忽略),避免二进制经 snapshot 通道损坏。
# package.sh 打包前自动调用;手动:bash native/apple/decode_icons.sh
set -euo pipefail
cd "$(dirname "$0")"
SRC="../../app/tool/icon_assets"
[ -d "$SRC" ] || { echo "找不到图标源 $SRC" >&2; exit 1; }

decode_dir() {
  local src_dir="$1" dst_dir="$2"
  mkdir -p "$dst_dir"
  local count=0
  for b64 in "$src_dir"/*.png.b64; do
    [ -e "$b64" ] || continue
    local name
    name="$(basename "$b64" .b64)"
    # base64 -d(GNU)/-D(BSD)兼容:优先 python3,无则 base64。
    if command -v python3 >/dev/null 2>&1; then
      python3 -c 'import base64,sys; open(sys.argv[2],"wb").write(base64.b64decode(open(sys.argv[1]).read()))' "$b64" "$dst_dir/$name"
    else
      base64 -d "$b64" > "$dst_dir/$name" 2>/dev/null || base64 -D -i "$b64" -o "$dst_dir/$name"
    fi
    count=$((count + 1))
  done
  echo "decode_icons: $dst_dir <- $count 个图标"
  [ "$count" -gt 0 ] || { echo "图标源为空: $src_dir" >&2; exit 1; }
}

decode_dir "$SRC/ios/Runner/Assets.xcassets/AppIcon.appiconset" \
  "App/Assets.xcassets/AppIcon.appiconset"
decode_dir "$SRC/macos/Runner/Assets.xcassets/AppIcon.appiconset" \
  "App/Assets.xcassets/AppIconMac.appiconset"
