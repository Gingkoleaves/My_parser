#!/usr/bin/env bash
# 从类 Rust 源文件生成可执行文件的完整验证脚本：
#   源代码(.mc) -> My_Codegen -> 汇编(.s) -> gcc -> 可执行文件 -> 运行 -> 退出码
#
# 用法：
#   cd Easy_Codegen
#   cargo build --release --bin My_Codegen
#   ./examples/run.sh

set -euo pipefail
cd "$(dirname "$0")/.."

BIN=./target/release/My_Codegen
if [ ! -x "$BIN" ]; then
    echo "未找到 $BIN，请先运行: cargo build --release --bin My_Codegen"
    exit 1
fi

OUT_DIR=$(mktemp -d)
trap 'rm -rf "$OUT_DIR"' EXIT

for src in examples/*.mc; do
    name=$(basename "$src" .mc)
    echo "===== $name ====="
    "$BIN" "$src" > "$OUT_DIR/$name.s"
    gcc "$OUT_DIR/$name.s" -o "$OUT_DIR/$name"
    set +e
    "$OUT_DIR/$name"
    code=$?
    set -e
    echo "退出码: $code"
done
