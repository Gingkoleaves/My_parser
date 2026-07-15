//! 数组 / 元组 / 引用的端到端目标代码测试。方法同 run_programs.rs：
//! 编译到汇编 -> `as` 汇编 + `ld` 链接（不经过 gcc）-> 执行 -> 检查退出码。

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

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
    let dir = std::env::temp_dir().join("easy_codegen_tests_compound");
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
        .expect("无法运行 as");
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
        .expect("无法运行 ld");
    assert!(
        link.status.success(),
        "链接失败:\n{}\n----- 生成的汇编 -----\n{}",
        String::from_utf8_lossy(&link.stderr),
        asm
    );

    let run = Command::new(&bin_path).output().expect("无法执行");
    run.status.code().expect("进程应正常退出")
}

#[test]
fn array_literal_index_sum() {
    let src = "
fn main() -> i32 {
    let mut a = [10,20,30];
    return a[0]+a[1]+a[2];
}";
    assert_eq!(run(src), 60);
}

#[test]
fn array_index_assignment() {
    let src = "
fn main() -> i32 {
    let mut a:[i32;3] = [1,2,3];
    a[1] = 99;
    return a[0]+a[1]+a[2];
}";
    assert_eq!(run(src), 1 + 99 + 3);
}

#[test]
fn nested_array() {
    let src = "
fn main() -> i32 {
    let mut a:[[i32;2];2] = [[1,2],[3,4]];
    return a[0][0] + a[0][1] + a[1][0] + a[1][1];
}";
    assert_eq!(run(src), 10);
}

#[test]
fn array_for_in_iteration() {
    let src = "
fn main() -> i32 {
    let mut a = [5,6,7,8];
    let mut sum:i32 = 0;
    for mut x in a {
        sum = sum + x;
    }
    return sum;
}";
    assert_eq!(run(src), 26);
}

#[test]
fn array_as_function_param_is_copied() {
    // 数组按值传递（Copy 语义）：函数内修改不影响调用者的原始数组。
    let src = "
fn zero_first(mut a:[i32;3]) -> i32 {
    a[0] = 0;
    return a[0]+a[1]+a[2];
}
fn main() -> i32 {
    let mut a = [7,8,9];
    let mut inner = zero_first(a);
    return inner*100 + (a[0]+a[1]+a[2]);
}";
    // inner = 0+8+9 = 17 -> 1700；调用者的 a 应保持 7+8+9=24 不变。
    // Unix 退出码截断为无符号字节：(1700+24) mod 256 = 1724 mod 256 = 188。
    assert_eq!(run(src), (17 * 100 + 24) % 256);
}

#[test]
fn tuple_literal_field_access() {
    let src = "
fn main() -> i32 {
    let mut t = (10, 20, 30);
    return t.0 + t.1 + t.2;
}";
    assert_eq!(run(src), 60);
}

#[test]
fn tuple_field_assignment() {
    let src = "
fn main() -> i32 {
    let mut t:(i32,i32) = (1,2);
    t.0 = 100;
    return t.0 + t.1;
}";
    assert_eq!(run(src), 102);
}

#[test]
fn reference_read_and_mutation() {
    let src = "
fn main() -> i32 {
    let mut a:i32 = 1;
    let mut b = &mut a;
    *b = 42;
    return a;
}";
    assert_eq!(run(src), 42);
}

#[test]
fn immutable_reference_read() {
    let src = "
fn main() -> i32 {
    let mut a:i32 = 21;
    let mut b = &a;
    let mut c = *b;
    return c*2;
}";
    assert_eq!(run(src), 42);
}

#[test]
fn array_of_tuples() {
    let src = "
fn main() -> i32 {
    let mut a = [(1,2),(3,4)];
    return a[0].0 + a[0].1 + a[1].0 + a[1].1;
}";
    assert_eq!(run(src), 10);
}
