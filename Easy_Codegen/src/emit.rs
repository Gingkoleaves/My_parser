//! x86-64（Intel 语法，GNU `as` 可直接汇编）目标代码生成。
//!
//! 设计要点（详见课程设计报告"目标代码生成"一节）：
//! - 统一使用 8 字节（quad word）栈槽存放一切标量（i32 / bool / 引用指针 /
//!   单元类型），算术运算一律用 64 位寄存器完成；这是为了避免 32/64 位
//!   混合运算带来的符号扩展/截断细节，代价是浪费部分栈空间，属于工程简化。
//! - 数组/元组是定长复合值，在自己的连续栈槽中按元素/字段顺序存放，
//!   大小与偏移由 [`crate::layout`] 静态推导。
//! - 引用在 IR 中体现为形如 `"&x"` / `"&mut x"` 的字面 place 字符串（见
//!   `easy_analyzer::semantic` 对 `UnaryOp::Ref`/`RefMut` 的处理），本模块
//!   在读取操作数时识别该前缀并生成 `lea` 取址，其余情况按普通变量读取。
//! - 复合类型的函数参数按"调用者构造好数据、传递其栈地址，被调用者在
//!   序言中整体拷贝一份到自己栈帧"的方案实现值传递（Copy）语义，标量
//!   参数直接按寄存器/栈传值，二者在参数寄存器分配上一视同仁（每个实参
//!   占用一个寄存器或一个栈字）。
//! - 每个函数体内的标签（`L1`, `L2`, ...）和临时变量名（`t1`, `t2`, ...）
//!   由 `easy_analyzer` 用一个贯穿整个程序的计数器生成，天然全局唯一，
//!   因此汇编标签无需按函数重整名字。
//! - 若程序含 `main` 函数，额外生成自持的 `_start` 入口（直接发起
//!   Linux `exit` 系统调用），使生成的 `.s` 文件只需 `as` + `ld`
//!   （汇编器 + 链接器，均非"另一个编译器"）即可产出独立可执行文件，
//!   不依赖 `gcc`/C 运行时/libc。

use std::fmt::Write as _;

use easy_analyzer::Quadruple;

use crate::layout::{self, is_immediate, FrameLayout, SizeInfo};

const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

/// 生成整个程序的 x86-64 汇编（GNU `as`，Intel 语法）。
pub fn generate(quads: &[Quadruple]) -> String {
    let mut out = String::new();
    out.push_str("# 由 Easy_Codegen 自动生成：GNU as / Intel 语法\n");
    out.push_str(".intel_syntax noprefix\n");
    out.push_str(".text\n");

    let funcs = split_functions(quads);
    let has_main = funcs.iter().any(|f| f.name == "main");
    for func in &funcs {
        emit_function(&mut out, func);
    }

    if has_main {
        emit_start(&mut out);
    }

    // 避免链接器发出"缺少 GNU-stack note，隐含可执行栈"的警告。
    out.push_str(".section .note.GNU-stack,\"\",@progbits\n");
    out
}

/// 独立入口点：不依赖 C 运行时，直接调用 `main` 后用其返回值发起
/// `exit` 系统调用（Linux x86-64：`rax=60`，`rdi=退出码`）。
/// ELF 可执行文件的默认入口符号即为 `_start`（`ld` 无需 `-e` 也能识别）。
fn emit_start(out: &mut String) {
    out.push_str("\n.globl _start\n");
    out.push_str("_start:\n");
    out.push_str("    call main\n");
    out.push_str("    mov edi, eax\n"); // main 的 i32 返回值 -> exit 状态码
    out.push_str("    mov eax, 60\n"); // sys_exit
    out.push_str("    syscall\n");
}

struct FuncQuads<'a> {
    name: String,
    body: &'a [Quadruple],
}

fn split_functions(quads: &[Quadruple]) -> Vec<FuncQuads<'_>> {
    let mut funcs = Vec::new();
    let mut i = 0;
    while i < quads.len() {
        if quads[i].op == "FUNC" {
            let name = quads[i].arg1.clone();
            let start = i + 1;
            let mut j = start;
            while j < quads.len() && !(quads[j].op == "END_FUNC" && quads[j].arg1 == name) {
                j += 1;
            }
            funcs.push(FuncQuads {
                name,
                body: &quads[start..j.min(quads.len())],
            });
            i = j + 1;
        } else {
            i += 1;
        }
    }
    funcs
}

fn disp(n: i64) -> String {
    if n >= 0 {
        format!("+{}", n)
    } else {
        format!("{}", n)
    }
}

fn emit_function(out: &mut String, f: &FuncQuads<'_>) {
    let fl = layout::analyze_function(f.body);
    let epilogue = format!("{}__epilogue", f.name);

    let _ = writeln!(out, "\n.globl {}", f.name);
    let _ = writeln!(out, "{}:", f.name);
    let _ = writeln!(out, "    push rbp");
    let _ = writeln!(out, "    mov rbp, rsp");
    let _ = writeln!(out, "    sub rsp, {}", fl.frame_size);

    // 阶段一：把全部寄存器/栈传入的实参原样存进各自的形参槽位。
    // 标量形参这一步已经完成；复合类型形参此时槽位里暂存的是"源地址"。
    for (i, pname) in fl.params.iter().enumerate() {
        let off = fl.offset_of(pname);
        if i < 6 {
            let _ = writeln!(out, "    mov [rbp{}], {}", disp(off), ARG_REGS[i]);
        } else {
            let stack_off = 16 + 8 * (i as i64 - 6);
            let _ = writeln!(out, "    mov rax, [rbp{}]", disp(stack_off));
            let _ = writeln!(out, "    mov [rbp{}], rax", disp(off));
        }
    }
    // 阶段二：复合类型形参按"源地址 -> 本地槽位"整体拷贝，实现按值传递。
    for pname in &fl.params {
        if let SizeInfo::Array { .. } | SizeInfo::Tuple { .. } = fl.size_of(pname) {
            let off = fl.offset_of(pname);
            let slots = fl.size_of(pname).slots();
            let _ = writeln!(out, "    mov rsi, [rbp{}]", disp(off));
            let _ = writeln!(out, "    lea rdi, [rbp{}]", disp(off));
            let _ = writeln!(out, "    mov rcx, {}", slots);
            let _ = writeln!(out, "    rep movsq");
        }
    }

    let mut call_args: Vec<String> = Vec::new();
    for q in f.body {
        emit_quad(out, &fl, q, &epilogue, &mut call_args);
    }

    let _ = writeln!(out, "{}:", epilogue);
    let _ = writeln!(out, "    leave");
    let _ = writeln!(out, "    ret");
}

/// 读取操作数 `place` 的值到寄存器 `reg`（识别立即数 / `&x` 取址 / 变量读取）。
fn load(out: &mut String, fl: &FrameLayout, place: &str, reg: &str) {
    if is_immediate(place) {
        let _ = writeln!(out, "    mov {}, {}", reg, place);
        return;
    }
    if let Some(rest) = place.strip_prefix("&mut ") {
        let _ = writeln!(out, "    lea {}, [rbp{}]", reg, disp(fl.offset_of(rest)));
        return;
    }
    if let Some(rest) = place.strip_prefix('&') {
        let _ = writeln!(out, "    lea {}, [rbp{}]", reg, disp(fl.offset_of(rest)));
        return;
    }
    let _ = writeln!(out, "    mov {}, [rbp{}]", reg, disp(fl.offset_of(place)));
}

/// 把寄存器 `reg` 的值写回标量操作数 `place` 的栈槽。
fn store(out: &mut String, fl: &FrameLayout, place: &str, reg: &str) {
    let _ = writeln!(out, "    mov [rbp{}], {}", disp(fl.offset_of(place)), reg);
}

/// 整体拷贝 `slots` 个 8 字节槽位，从 `src_off` 到 `dst_off`（均为相对 rbp 的偏移）。
fn bulk_copy(out: &mut String, src_off: i64, dst_off: i64, slots: usize) {
    let _ = writeln!(out, "    lea rsi, [rbp{}]", disp(src_off));
    let _ = writeln!(out, "    lea rdi, [rbp{}]", disp(dst_off));
    let _ = writeln!(out, "    mov rcx, {}", slots);
    let _ = writeln!(out, "    rep movsq");
}

/// 为函数调用实参加载合适的值：标量按值传递；数组/元组按"源地址"传递。
fn load_arg(out: &mut String, fl: &FrameLayout, place: &str, reg: &str) {
    if is_immediate(place) || place.starts_with('&') {
        load(out, fl, place, reg);
        return;
    }
    match fl.size_of(place) {
        SizeInfo::Scalar => load(out, fl, place, reg),
        SizeInfo::Array { .. } | SizeInfo::Tuple { .. } => {
            let _ = writeln!(out, "    lea {}, [rbp{}]", reg, disp(fl.offset_of(place)));
        }
    }
}

fn emit_quad(
    out: &mut String,
    fl: &FrameLayout,
    q: &Quadruple,
    epilogue: &str,
    call_args: &mut Vec<String>,
) {
    let _ = writeln!(out, "    # {} {} {} {}", q.op, q.arg1, q.arg2, q.result);
    match q.op.as_str() {
        "PARAM_DECL" | "ARRAY" | "TUPLE" => {
            // 已在序言 / 布局分析阶段处理，运行期无需生成指令。
        }
        "LABEL" => {
            let _ = writeln!(out, "{}:", q.arg1);
        }
        "GOTO" => {
            let _ = writeln!(out, "    jmp {}", q.result);
        }
        "IF_FALSE" => {
            load(out, fl, &q.arg1, "rax");
            let _ = writeln!(out, "    cmp rax, 0");
            let _ = writeln!(out, "    je {}", q.result);
        }
        "BREAK" | "CONTINUE" => {
            let _ = writeln!(out, "    jmp {}", q.result);
        }
        "=" => match fl.size_of(&q.result) {
            SizeInfo::Scalar => {
                load(out, fl, &q.arg1, "rax");
                store(out, fl, &q.result, "rax");
            }
            compound => {
                bulk_copy(
                    out,
                    fl.offset_of(&q.arg1),
                    fl.offset_of(&q.result),
                    compound.slots(),
                );
            }
        },
        "*=" => {
            // *p = value；q.result 是"指针值所在的 place"，先取其值得到目标地址。
            load(out, fl, &q.arg1, "rax");
            load(out, fl, &q.result, "rcx");
            let _ = writeln!(out, "    mov [rcx], rax");
        }
        "DEREF" => {
            load(out, fl, &q.arg1, "rcx");
            let _ = writeln!(out, "    mov rax, [rcx]");
            store(out, fl, &q.result, "rax");
        }
        "NEG" => {
            load(out, fl, &q.arg1, "rax");
            let _ = writeln!(out, "    neg rax");
            store(out, fl, &q.result, "rax");
        }
        "+" | "-" | "*" => {
            load(out, fl, &q.arg1, "rax");
            load(out, fl, &q.arg2, "rcx");
            let ins = match q.op.as_str() {
                "+" => "add rax, rcx",
                "-" => "sub rax, rcx",
                "*" => "imul rax, rcx",
                _ => unreachable!(),
            };
            let _ = writeln!(out, "    {}", ins);
            store(out, fl, &q.result, "rax");
        }
        "/" => {
            load(out, fl, &q.arg1, "rax");
            load(out, fl, &q.arg2, "rcx");
            let _ = writeln!(out, "    cqo");
            let _ = writeln!(out, "    idiv rcx");
            store(out, fl, &q.result, "rax");
        }
        "<" | "<=" | ">" | ">=" | "==" | "!=" => {
            load(out, fl, &q.arg1, "rax");
            load(out, fl, &q.arg2, "rcx");
            let _ = writeln!(out, "    cmp rax, rcx");
            let setcc = match q.op.as_str() {
                "<" => "setl",
                "<=" => "setle",
                ">" => "setg",
                ">=" => "setge",
                "==" => "sete",
                "!=" => "setne",
                _ => unreachable!(),
            };
            let _ = writeln!(out, "    {} al", setcc);
            let _ = writeln!(out, "    movzx eax, al");
            store(out, fl, &q.result, "rax");
        }
        "[]=" => {
            let elem_info = match fl.size_of(&q.result) {
                SizeInfo::Array { elem, .. } => (*elem).clone(),
                _ => SizeInfo::Scalar,
            };
            load(out, fl, &q.arg2, "rax");
            let _ = writeln!(out, "    imul rax, rax, {}", elem_info.bytes());
            let _ = writeln!(out, "    lea rcx, [rbp{}]", disp(fl.offset_of(&q.result)));
            let _ = writeln!(out, "    add rcx, rax");
            match elem_info {
                SizeInfo::Scalar => {
                    load(out, fl, &q.arg1, "rdx");
                    let _ = writeln!(out, "    mov [rcx], rdx");
                }
                compound => {
                    let _ = writeln!(out, "    mov rdi, rcx");
                    let _ = writeln!(out, "    lea rsi, [rbp{}]", disp(fl.offset_of(&q.arg1)));
                    let _ = writeln!(out, "    mov rcx, {}", compound.slots());
                    let _ = writeln!(out, "    rep movsq");
                }
            }
        }
        "INDEX" => {
            let elem_info = match fl.size_of(&q.arg1) {
                SizeInfo::Array { elem, .. } => (*elem).clone(),
                _ => SizeInfo::Scalar,
            };
            load(out, fl, &q.arg2, "rax");
            let _ = writeln!(out, "    imul rax, rax, {}", elem_info.bytes());
            let _ = writeln!(out, "    lea rcx, [rbp{}]", disp(fl.offset_of(&q.arg1)));
            let _ = writeln!(out, "    add rcx, rax");
            match elem_info {
                SizeInfo::Scalar => {
                    let _ = writeln!(out, "    mov rax, [rcx]");
                    store(out, fl, &q.result, "rax");
                }
                compound => {
                    let _ = writeln!(out, "    mov rsi, rcx");
                    let _ = writeln!(out, "    lea rdi, [rbp{}]", disp(fl.offset_of(&q.result)));
                    let _ = writeln!(out, "    mov rcx, {}", compound.slots());
                    let _ = writeln!(out, "    rep movsq");
                }
            }
        }
        ".=" => {
            let tuple_info = fl.size_of(&q.result);
            let idx: usize = q.arg2.parse().unwrap_or(0);
            let field_off = tuple_info.tuple_field_offset(idx);
            let field_info = match &tuple_info {
                SizeInfo::Tuple { fields } => fields.get(idx).cloned().unwrap_or(SizeInfo::Scalar),
                _ => SizeInfo::Scalar,
            };
            let target_off = fl.offset_of(&q.result) + field_off;
            match field_info {
                SizeInfo::Scalar => {
                    load(out, fl, &q.arg1, "rax");
                    let _ = writeln!(out, "    mov [rbp{}], rax", disp(target_off));
                }
                compound => {
                    bulk_copy(out, fl.offset_of(&q.arg1), target_off, compound.slots());
                }
            }
        }
        "FIELD" => {
            let tuple_info = fl.size_of(&q.arg1);
            let idx: usize = q.arg2.parse().unwrap_or(0);
            let field_off = tuple_info.tuple_field_offset(idx);
            let field_info = match &tuple_info {
                SizeInfo::Tuple { fields } => fields.get(idx).cloned().unwrap_or(SizeInfo::Scalar),
                _ => SizeInfo::Scalar,
            };
            let src_off = fl.offset_of(&q.arg1) + field_off;
            match field_info {
                SizeInfo::Scalar => {
                    let _ = writeln!(out, "    mov rax, [rbp{}]", disp(src_off));
                    store(out, fl, &q.result, "rax");
                }
                compound => {
                    bulk_copy(out, src_off, fl.offset_of(&q.result), compound.slots());
                }
            }
        }
        "PARAM" => {
            call_args.push(q.arg1.clone());
        }
        "CALL" => {
            let n = call_args.len();
            for i in (6..n).rev() {
                load_arg(out, fl, &call_args[i], "rax");
                let _ = writeln!(out, "    push rax");
            }
            for (i, reg) in ARG_REGS.iter().enumerate().take(n.min(6)) {
                load_arg(out, fl, &call_args[i], reg);
            }
            let _ = writeln!(out, "    call {}", q.arg1);
            if n > 6 {
                let _ = writeln!(out, "    add rsp, {}", (n - 6) * 8);
            }
            if q.result != "_" && !q.result.is_empty() {
                store(out, fl, &q.result, "rax");
            }
            call_args.clear();
        }
        "RETURN" => {
            if q.arg1 != "_" && !q.arg1.is_empty() {
                load(out, fl, &q.arg1, "rax");
            }
            let _ = writeln!(out, "    jmp {}", epilogue);
        }
        other => {
            let _ = writeln!(out, "    # 未处理的操作码：{}", other);
        }
    }
}
