//! Easy_Codegen：把 `Easy_Analyzer` 产生的四元式中间代码翻译为
//! x86-64（GNU `as`，Intel 语法）目标代码，可用 `gcc`/`as`+`ld` 直接
//! 汇编、链接为可执行文件运行。
//!
//! 公共入口：
//! - [`generate_asm`]：四元式 -> 汇编文本。
//! - [`compile_source`]：源代码 -> （词法/语法/语义结果 + 汇编文本）的一遍编译便捷封装。

pub mod emit;
pub mod layout;

use easy_analyzer::{AnalysisResult, Quadruple};

/// 四元式列表 -> x86-64 汇编文本。
pub fn generate_asm(quads: &[Quadruple]) -> String {
    emit::generate(quads)
}

#[derive(Debug)]
pub struct CompileOutput {
    pub semantic_errors: Vec<String>,
    pub quadruples: Vec<Quadruple>,
    pub assembly: Option<String>,
}

/// 一遍编译：词法 -> 语法 -> 语义分析/中间代码 -> 目标代码。
/// 若词法或语法阶段失败，返回 `Err`；若存在语义错误，仍返回四元式但
/// `assembly` 为 `None`（语义有误时不生成目标代码）。
pub fn compile_source(source: &str) -> Result<CompileOutput, String> {
    let lex = easy_lexer::lex(source);
    if !lex.errors.is_empty() {
        let msgs: Vec<String> = lex
            .errors
            .iter()
            .map(|e| format!("[词法错误] {}:{}: {}", e.position.line, e.position.column, e.message))
            .collect();
        return Err(msgs.join("\n"));
    }

    let program = easy_parser::parse_program_ast(&lex.tokens).map_err(|e| format!("[语法错误] {}", e))?;

    let AnalysisResult {
        semantic_errors,
        quadruples,
    } = easy_analyzer::analyze(&program);

    let sem_msgs: Vec<String> = semantic_errors.iter().map(|e| e.message.clone()).collect();

    let assembly = if sem_msgs.is_empty() {
        Some(generate_asm(&quadruples))
    } else {
        None
    };

    Ok(CompileOutput {
        semantic_errors: sem_msgs,
        quadruples,
        assembly,
    })
}
