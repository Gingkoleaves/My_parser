#!/usr/bin/env bash
# 从类 Rust 源文件生成可执行文件的完整验证脚本：
#   源代码(.mc) -> My_Codegen -> 汇编(.s) -> as 汇编 -> ld 链接 -> 可执行文件 -> 运行 -> 退出码
# 全程只使用 My_Codegen（本项目产物）+ GNU 汇编器/链接器，不依赖 gcc 或任何
# 其他编译器/C 运行时；生成的可执行文件是静态链接、自持 _start 入口的
# 独立 ELF 二进制。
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
    as "$OUT_DIR/$name.s" -o "$OUT_DIR/$name.o"
    ld "$OUT_DIR/$name.o" -o "$OUT_DIR/$name"
    set +e
    "$OUT_DIR/$name"
    code=$?
    set -e
    echo "退出码: $code"
done
