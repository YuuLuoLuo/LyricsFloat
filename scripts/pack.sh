#!/usr/bin/env bash
# 一键打包 release：前端构建 -> Rust 构建（必须带 custom-protocol）-> 复制成带版本号的文件名。
#
# 版本号来源：src-tauri/src/about.rs 的 APP_VERSION（如 26.11_2）。
# exe 的文件属性来自 Cargo.toml 的 version（26.11.2，资源格式写不了下划线），
# 两者由 cargo test 的 version_matches_cargo 守着，改版本时两处一起改。
#
# 用法：bash scripts/pack.sh [后缀]
#   无参数  -> release/LyricsFloat.exe（正式产物，Release 资产名稳定）
#   带后缀  -> release/LyricsFloat<后缀>.exe（测试分支产物，版本号不变，只靠文件名区分）
# 例如：bash scripts/pack.sh _viz  ->  release/LyricsFloat_viz.exe
set -euo pipefail
cd "$(dirname "$0")/.."

SUFFIX="${1:-}"
case "$SUFFIX" in
  *[!A-Za-z0-9._-]*)
    echo "后缀只允许字母、数字、点、下划线和短横线" >&2
    exit 1
    ;;
esac

VER=$(sed -n 's/.*APP_VERSION: &str = "\([^"]*\)".*/\1/p' src-tauri/src/about.rs | head -1)
if [ -z "$VER" ]; then
  echo "读不到 APP_VERSION，检查 src-tauri/src/about.rs" >&2
  exit 1
fi
echo "==> 目标版本 $VER"

echo "==> 1/3 前端构建"
npx vite build

echo "==> 2/3 Rust release 构建（带 custom-protocol）"
# shellcheck disable=SC1091
source scripts/msvc-env.sh
cargo build --release --features custom-protocol --manifest-path src-tauri/Cargo.toml

echo "==> 3/3 复制产物"
mkdir -p release
# 产物名固定 LyricsFloat.exe（不再带版本号）：Release 资产名稳定，
# README 的 /releases/latest/download/LyricsFloat.exe 才能真正"直接下载最新版"。
# 版本号照样写在 exe 的文件属性里（ProductVersion / FileVersion，来自 Cargo.toml），
# 右键属性就能看到，也能被自动更新逻辑读到。
OUT="release/LyricsFloat${SUFFIX}.exe"
# 用户常常正开着上一版（release 里的这个 exe），Windows 会锁住它导致 cp 失败。
# 改名是允许的：先把它挪进 target，再写新产物，运行中的实例不受影响。
if ! cp src-tauri/target/release/lyricsfloat.exe "$OUT" 2>/dev/null; then
  echo "  旧产物正在运行，改名挪开后再写入"
  mv "$OUT" "src-tauri/target/LyricsFloat_prev.exe" 2>/dev/null || true
  cp src-tauri/target/release/lyricsfloat.exe "$OUT"
fi
# 注意：Windows 文件名大小写不敏感，这里**不要**再 rm 小写的 lyricsfloat.exe ——
# 那就是刚复制出来的这个文件，会把产物删掉。只清历史遗留的旧名字。
rm -f release/lyric-board.exe
# 不再统一清 release 里的其它 exe：现在同一个版本号会有多个产物
# （正式包 + 各测试分支的 _viz / _tray），它们共存才有意义。
echo "完成：$OUT（版本 $VER 已写进文件属性）"
