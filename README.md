# TJ_CompileTheory

这是编译原理课程设计仓库，当前代码实现了类 Rust 语言的完整一遍编译流水线：词法分析、语法分析、语义分析、四元式中间代码生成、**x86-64 目标代码生成**，并提供一个本地 Web 展示与运行页面。

本 README 描述当前代码版本的真实结构、功能和运行方式。历史报告、旧版设计文档和 `Resources/Rust.pptx` 中的项目描述可能已经过时，各阶段完成度请以源码和测试结果为准；最终课程设计报告见 `Resources/Task3/report.pdf`。

## 项目结构

- `Easy_Lexer/`：词法分析器 crate，提供库函数 `easy_lexer::lex` 和命令行程序 `My_Lexer`。
- `Easy_Parser/`：语法分析器 crate，依赖 `Easy_Lexer`，输出 JSON AST，提供命令行程序 `My_Parser`。
- `Easy_Analyzer/`：语义分析器，依赖 `Easy_Lexer` 与 `Easy_Parser`，进行语义分析并生成四元式，提供命令行程序 `My_Analyzer`。
- `Easy_Codegen/`：目标代码生成器，依赖 `Easy_Analyzer`，把四元式翻译为 x86-64 目标代码，含自持 `_start` 入口，只需 GNU `as`（汇编）+ `ld`（链接）即可产出独立可执行文件，不依赖 gcc 或任何其他编译器/C 运行时，提供命令行程序 `My_Codegen`。
- `Easy_Server/`：Axum 本地服务，串联 lexer/parser/analyzer/codegen，向前端返回 token、AST、语义错误、四元式、目标代码，并提供 `/api/run` 实际汇编链接运行的演示接口。
- `index.html`：本地 Web 前端页面，由 `Easy_Server` 内嵌提供，含"目标代码"与"运行"标签页。
- `Resources/Task1/`、`Resources/Task2/`、`Resources/Task3/`：历次大作业的设计报告（词法语法分析 / 语义分析与中间代码 / 目标代码生成与整体总结），`Resources/Task3/report.pdf` 是最终课程设计的设计说明书。

当前仓库没有顶层 Cargo workspace，因此需要分别进入各 crate 目录运行构建、测试和命令行程序。

## 当前功能

### 词法分析

`Easy_Lexer` 支持：

- 关键字：`i32`、`let`、`if`、`else`、`while`、`return`、`mut`、`fn`、`for`、`in`、`loop`、`break`、`continue`。
- 标识符、整数、赋值号、算术/比较运算符、括号、分号、冒号、逗号、箭头、点、范围运算符 `..` 和结束符 `#`。
- 单行注释 `//` 与块注释 `/* ... */`。
- token 的原始文本、类别、行号和列号。
- 词法错误收集，例如非法字符、未闭合块注释等。

### 语法分析

`Easy_Parser` 是手写递归下降语法分析器，输入 token 流并输出 AST。当前支持：

- 函数声明、参数列表、`mut` 属性、返回类型和语句块。
- 空语句、变量声明、赋值、表达式语句、`return`。
- `i32`、引用类型、数组类型、元组类型和单元类型 `()`。
- 常量、变量、括号表达式、一元运算、算术运算、比较运算、函数调用。
- `if`、`else`、`else if`、`while`、`for`、`loop`、`break`、`continue`。
- 数组字面量、数组索引、元组字面量、元组字段访问。
- 表达式块、`if` 表达式和 `loop` 表达式。

### 语义分析与中间代码

`Easy_Analyzer` 是作业二的核心实现。公共入口是 `easy_analyzer::analyze(&Program)`，输出：

- `semanticErrors`：语义错误列表。
- `quadruples`：四元式中间代码列表。

已实现的主要检查与生成能力包括：

- 函数签名收集、重复函数检查、参数声明、`main` 入口检查。
- 变量作用域、shadowing、类型推断、未初始化使用检查。
- 不可变变量二次赋值检查。
- 返回值类型与函数声明返回类型匹配检查。
- 表达式类型检查：整数算术、比较、函数实参数量与类型、无返回值函数作为右值等。
- 控制流四元式：`LABEL`、`GOTO`、`IF_FALSE`。
- 函数四元式：`FUNC`、`PARAM_DECL`、`PARAM`、`CALL`、`RETURN`、`END_FUNC`。
- 复合类型四元式：`ARRAY`、`TUPLE`、`INDEX`、`FIELD`、`[]=`、`.=`。
- 引用相关检查：不可变引用、可变引用、解引用读写、基础借用冲突检查。

作业二 PPT 第 25 页要求的最低规则范围：

```text
0.1, 0.2, 0.3,
1.1, 1.2, 1.3, 1.4, 1.5,
2.0, 2.1, 2.2,
3.1, 3.2, 3.3, 3.4, 3.5,
4.1,
5.0, 5.1
```

这些强制项在当前 analyzer 测试中已覆盖并通过。非强制扩展规则的完成情况见 `Resources/Task2/ASSIGNMENT2_COMPLETION.md`。

### 目标代码生成

`Easy_Codegen` 把四元式翻译为 x86-64（GNU `as`，Intel 语法）汇编代码。若程序含 `main` 函数，生成的汇编还含一个自持的 `_start` 入口（直接发起 Linux `exit` 系统调用，见下），因此**只需 `as`（汇编）+ `ld`（链接）即可产出独立可执行文件，全程不依赖 gcc 或任何其他编译器/C 运行时**——从源文件到可执行文件的每一步都由本项目自己的工具链（`My_Codegen`）+ 操作系统级的汇编器/链接器完成。公共入口：

- `easy_codegen::generate_asm(&[Quadruple]) -> String`：四元式 -> 汇编文本。
- `easy_codegen::compile_source(&str) -> Result<CompileOutput, String>`：源代码 -> 汇编的一遍编译便捷封装。

核心设计（详见 `Resources/Task3/report.pdf` 第 4 节）：

- 统一用 8 字节栈槽存放标量值，算术运算一律用 64 位寄存器完成。
- 数组/元组的大小通过解析 `PARAM_DECL` 类型字符串、以及对 `ARRAY`/`TUPLE`/`=`/`INDEX`/`FIELD` 四元式做前向静态传播来推导（四元式本身不带类型标注）。
- 复合类型函数参数按"调用者传源地址、被调用者在序言中整体拷贝一份到本地栈槽"的方案实现按值传递（Copy 语义）。
- 引用在 IR 中体现为 `"&x"`/`"&mut x"` 字面量 place 字符串，读取操作数时识别该前缀生成 `lea` 取址。
- 约定 `main` 函数返回值即进程退出码，用于在没有 I/O 语句的语言里验证程序运行结果；`_start` 入口调用 `main` 后把其返回值放进 `edi`，执行 `mov eax, 60; syscall`（`sys_exit`）退出，因此生成的可执行文件是**静态链接、无任何动态库依赖**的独立 ELF 二进制（`ldd` 会报告"not a dynamic executable"）。

已知限制：不支持函数返回复合类型、不支持解引用复合类型指针、未做寄存器分配等后端优化、未做数组下标运行期越界检查（详见报告"已知限制"一节）。

## 本地运行

### 环境要求

- Rust stable
- Cargo
- 首次构建需要能够访问 crates.io 下载依赖

### 运行词法分析器

```powershell
cd D:\TJ_CompileTheory\Easy_Lexer
cargo run --bin My_Lexer -- examples\hello.mc
```

也可以从标准输入读取：

```powershell
cd D:\TJ_CompileTheory\Easy_Lexer
"if=123" | cargo run --bin My_Lexer
```

### 运行语法分析器

```powershell
cd D:\TJ_CompileTheory\Easy_Parser
cargo run --bin My_Parser -- ..\Easy_Lexer\examples\hello.mc
```

从标准输入读取时会直接打印 JSON AST：

```powershell
cd D:\TJ_CompileTheory\Easy_Parser
@'
fn main() {
    let mut x:i32 = 1;
    while x < 10 {
        x = x + 1;
    }
    return;
}
'@ | cargo run --bin My_Parser
```

### 运行语义分析与四元式生成

```powershell
cd D:\TJ_CompileTheory\Easy_Analyzer
@'
fn add(mut a:i32, b:i32) -> i32 {
    let mut acc:i32;
    acc = a + b * 2;
    if acc > 10 {
        acc = acc - 1;
    }
    while acc != 0 {
        acc = acc - 1;
    }
    return acc;
}

fn main() {
    let answer:i32 = add(1, 2);
}
'@ | cargo run --bin My_Analyzer
```

输出为 JSON，包含 `semanticErrors` 和 `quadruples`。

### 运行目标代码生成器

只需本机安装 GNU 汇编器/链接器（`as`/`ld`，Linux 上随 binutils 自带，通常已预装）即可把生成的汇编变成可执行文件——**不需要 gcc**：

```bash
cd Easy_Codegen
cargo run --bin My_Codegen -- examples/factorial.mc > out.s
as out.s -o out.o
ld out.o -o out
./out; echo $?      # main 的返回值即进程退出码，此例应输出 120（5!）
```

`Easy_Codegen/examples/` 下提供了 4 个可直接运行的示例源文件（递归、数组、循环、元组+引用），以及一键复现脚本：

```bash
cd Easy_Codegen
cargo build --release --bin My_Codegen
./examples/run.sh
```

### 运行 Web 页面

```powershell
cd D:\TJ_CompileTheory\Easy_Server
cargo run
```

启动后访问：

```text
http://127.0.0.1:3000
```

Web 接口 `/api/analyze` 会返回 token、AST、词法/语法/语义错误、四元式以及目标代码（`assembly` 字段）。`POST /api/run` 会把源代码编译到目标代码后用本机 `as`+`ld`（不经过 gcc）实际汇编、链接、运行（5 秒超时保护），返回退出码与 stdout/stderr，对应前端"运行"标签页的"汇编 + 链接 + 运行"按钮，是"输出目标代码（可汇编执行）的程序"这一要求的现场演示方式。前端编辑器增强能力依赖 CDN；离线环境下后端接口仍可本地运行（`/api/run` 额外依赖本机 `as`/`ld`）。

## 测试

分别进入各 crate 运行：

```powershell
cd D:\TJ_CompileTheory\Easy_Lexer
cargo test

cd D:\TJ_CompileTheory\Easy_Parser
cargo test

cd D:\TJ_CompileTheory\Easy_Analyzer
cargo test --test requirements_coverage
cargo test --test assignment2_ppt_matrix

cd D:\TJ_CompileTheory\Easy_Codegen
cargo test
```

最近一次作业二针对性测试结果：

- `cargo test --test requirements_coverage`：8 passed。
- `cargo test --test assignment2_ppt_matrix`：6 passed。

注意：`Easy_Analyzer` 中还保留了一批探索性 triage/probe 测试，用于暴露边界行为和未来改进点；因此全量 `cargo test` 可能受到非强制扩展探索用例影响。评估作业二 PPT 要求时，优先查看 `requirements_coverage` 和 `assignment2_ppt_matrix`。

`Easy_Codegen` 的测试是真正的端到端测试：编译源代码到目标代码后，用本机 `as`+`ld`（不经过 gcc）实际汇编、链接、运行生成的可执行文件，并校验进程退出码是否与预期一致（而不仅仅检查生成的汇编文本）：

- `cargo test --test run_programs`：14 passed（算术、比较、if/else/else-if、while、for、loop/break/continue、递归函数调用、多参数调用、表达式块/if 表达式作为返回值）。
- `cargo test --test compound_types`：10 passed（数组、元组、引用的构造/读写/按值传参/嵌套）。

运行 `Easy_Codegen` 测试需要本机安装 GNU `as`/`ld`（通常随 binutils 预装，无需 gcc）。
