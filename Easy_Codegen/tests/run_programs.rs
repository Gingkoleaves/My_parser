//! 端到端测试：源代码 -> 目标汇编 -> `as` 汇编 + `ld` 链接（不经过
//! gcc/任何其他编译器）-> 实际运行 -> 检查退出码。
//!
//! 约定：测试程序的 `main` 返回 `i32`，其返回值即进程退出码（`echo $?`），
//! 用来验证目标代码生成的正确性，而不仅仅是"能生成汇编文本"。生成的
//! `.s` 内含自持的 `_start` 入口（见 `emit::emit_start`），因此只需
//! GNU 汇编器/链接器即可产出独立可执行文件。

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// 编译并运行一段源代码，返回进程退出码。
fn run(source: &str) -> i32 {
    let output = easy_codegen::compile_source(source).unwrap_or_else(|e| {
        panic!("编译失败: {}", e);
    });
    assert!(
        output.semantic_errors.is_empty(),
        "存在语义错误: {:?}",
        output.semantic_errors
    );
    let asm = output.assembly.expect("应生成目标代码");

    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join("easy_codegen_tests");
    fs::create_dir_all(&dir).unwrap();
    let s_path: PathBuf = dir.join(format!("case_{}.s", id));
    let o_path: PathBuf = dir.join(format!("case_{}.o", id));
    let bin_path: PathBuf = dir.join(format!("case_{}", id));
    fs::write(&s_path, &asm).unwrap();

    let assemble = Command::new("as")
        .arg(&s_path)
        .arg("-o")
        .arg(&o_path)
        .output()
        .expect("无法运行 as，请确认已安装 GNU binutils");
    assert!(
        assemble.status.success(),
        "汇编失败:\n{}\n----- 生成的汇编 -----\n{}",
        String::from_utf8_lossy(&assemble.stderr),
        asm
    );

    let link = Command::new("ld")
        .arg(&o_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("无法运行 ld，请确认已安装 GNU binutils");
    assert!(
        link.status.success(),
        "链接失败:\n{}\n----- 生成的汇编 -----\n{}",
        String::from_utf8_lossy(&link.stderr),
        asm
    );

    let run = Command::new(&bin_path)
        .output()
        .expect("无法执行生成的可执行文件");
    run.status.code().expect("进程应正常退出（未被信号终止）")
}

#[test]
fn arithmetic_precedence() {
    assert_eq!(
        run("fn main() -> i32 { return 2+3*4-5; }"),
        (2 + 3 * 4 - 5) as i32
    );
}

#[test]
fn division_and_parens() {
    assert_eq!(run("fn main() -> i32 { return (10+6)/4; }"), 4);
}

#[test]
fn unary_neg() {
    assert_eq!(run("fn main() -> i32 { let mut a:i32=5; return -a+20; }"), 15);
}

#[test]
fn comparisons_drive_conditions() {
    // Bool 是与 i32 不同的独立类型（比较运算结果），只能用于 if/while 条件，
    // 不能直接赋给 i32 变量；这里通过条件分支间接验证比较运算的正确性。
    let src = "
fn main() -> i32 {
    let mut r:i32 = 0;
    if 1<2 { r = r+1; }
    if 3<=3 { r = r+1; }
    if 5>4 { r = r+1; }
    if 4>=4 { r = r+1; }
    if 5==5 { r = r+1; }
    if 5!=6 { r = r+1; }
    return r;
}";
    assert_eq!(run(src), 6);
}

#[test]
fn if_else_branches() {
    let src = "
fn classify(mut a:i32) -> i32 {
    if a>0 {
        return 1;
    } else if a<0 {
        return -1;
    } else {
        return 0;
    }
}
fn main() -> i32 {
    return classify(5) + classify(-5)*10 + classify(0)*100;
}";
    // classify(5)=1, classify(-5)=-1*10=-10, classify(0)=0 -> 1-10+0 = -9
    // Unix 退出码按无符号字节截断，-9 对应 256-9 = 247。
    assert_eq!(run(src), 247);
}

#[test]
fn while_loop_sum() {
    let src = "
fn main() -> i32 {
    let mut n:i32 = 5;
    let mut sum:i32 = 0;
    while n>0 {
        sum = sum + n;
        n = n - 1;
    }
    return sum;
}";
    assert_eq!(run(src), 15);
}

#[test]
fn for_range_sum() {
    let src = "
fn main() -> i32 {
    let mut sum:i32 = 0;
    for mut i in 0..5 {
        sum = sum + i;
    }
    return sum;
}";
    assert_eq!(run(src), 0 + 1 + 2 + 3 + 4);
}

#[test]
fn loop_break_continue() {
    let src = "
fn main() -> i32 {
    let mut i:i32 = 0;
    let mut sum:i32 = 0;
    loop {
        i = i + 1;
        if i > 10 {
            break;
        }
        if i == 5 {
            continue;
        }
        sum = sum + i;
    }
    return sum;
}";
    // sum = 1+2+3+4+6+7+8+9+10 = 50
    assert_eq!(run(src), 50);
}

#[test]
fn loop_expression_with_break_value() {
    let src = "
fn main() -> i32 {
    let mut i:i32 = 0;
    let mut r = loop {
        i = i + 1;
        if i == 7 {
            break i*2;
        }
    };
    return r;
}";
    assert_eq!(run(src), 14);
}

#[test]
fn recursion_factorial() {
    let src = "
fn fact(mut n:i32) -> i32 {
    if n <= 1 {
        return 1;
    }
    return n * fact(n-1);
}
fn main() -> i32 {
    return fact(5);
}";
    assert_eq!(run(src), 120);
}

#[test]
fn recursion_fibonacci() {
    let src = "
fn fib(mut n:i32) -> i32 {
    if n <= 1 {
        return n;
    }
    return fib(n-1) + fib(n-2);
}
fn main() -> i32 {
    return fib(10);
}";
    assert_eq!(run(src), 55);
}

#[test]
fn many_params_call() {
    let src = "
fn sum6(mut a:i32, mut b:i32, mut c:i32, mut d:i32, mut e:i32, mut f:i32) -> i32 {
    return a+b+c+d+e+f;
}
fn main() -> i32 {
    return sum6(1,2,3,4,5,6);
}";
    assert_eq!(run(src), 21);
}

#[test]
fn function_expr_block_as_body() {
    let src = "
fn compute(mut x:i32, mut y:i32) -> i32 {
    let mut t=x*x+x;
    t=t+x*y;
    t
}
fn main() -> i32 {
    return compute(3,4);
}";
    // t = 9+3=12; t=12+12=24
    assert_eq!(run(src), 24);
}

#[test]
fn if_expression_value() {
    let src = "
fn main() -> i32 {
    let mut a:i32 = 7;
    let mut b= if a>0 {
        1
    } else {
        0
    };
    return b*100;
}";
    assert_eq!(run(src), 100);
}
