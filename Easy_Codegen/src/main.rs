//! CLI：从 stdin 或文件读取类 Rust 源代码，输出 x86-64 目标汇编到 stdout。
//!
//! 用法：
//!   My_Codegen source.mc > out.s
//!   cat source.mc | My_Codegen > out.s
//!   gcc out.s -o out && ./out; echo $?

use std::env;
use std::fs;
use std::io::{self, Read};
use std::process;

fn main() {
    let args: Vec<String> = env::args().collect();
    let source = if args.len() >= 2 {
        match fs::read_to_string(&args[1]) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("无法读取文件 {}: {}", &args[1], e);
                process::exit(1);
            }
        }
    } else {
        let mut buf = String::new();
        if io::stdin().read_to_string(&mut buf).is_err() {
            eprintln!("无法读取 stdin");
            process::exit(1);
        }
        buf
    };

    match easy_codegen::compile_source(&source) {
        Ok(output) => {
            if !output.semantic_errors.is_empty() {
                for e in &output.semantic_errors {
                    eprintln!("[语义错误] {}", e);
                }
                process::exit(1);
            }
            match output.assembly {
                Some(asm) => print!("{}", asm),
                None => {
                    eprintln!("未能生成目标代码");
                    process::exit(1);
                }
            }
        }
        Err(e) => {
            eprintln!("{}", e);
            process::exit(1);
        }
    }
}
