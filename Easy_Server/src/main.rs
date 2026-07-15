use axum::{
    extract::Json,
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tower_http::cors::{Any, CorsLayer};

#[derive(Deserialize)]
struct AnalyzeRequest {
    source: String,
}

#[derive(Serialize)]
struct AnalyzeResponse {
    tokens: Vec<TokenView>,
    ast: Option<serde_json::Value>,
    #[serde(rename = "lexerErrors")]
    lexer_errors: Vec<String>,
    #[serde(rename = "parseError")]
    parse_error: Option<String>,
    #[serde(rename = "semanticErrors")]
    semantic_errors: Vec<String>,
    quadruples: Vec<QuadrupleView>,
    assembly: Option<String>,
}

#[derive(Serialize)]
struct QuadrupleView {
    index: usize,
    op: String,
    arg1: String,
    arg2: String,
    result: String,
}

#[derive(Serialize)]
struct TokenView {
    line: usize,
    col: usize,
    value: String,
    #[serde(rename = "type")]
    type_: String,
    #[serde(rename = "typeEnum")]
    type_enum: String,
}

async fn serve_index() -> Response {
    let html = include_str!("../../index.html");
    (StatusCode::OK, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
}

async fn analyze(Json(req): Json<AnalyzeRequest>) -> Json<AnalyzeResponse> {
    let lex_result = easy_lexer::lex(&req.source);

    let tokens: Vec<TokenView> = lex_result
        .tokens
        .iter()
        .map(|token| TokenView {
            line: token.position.line,
            col: token.position.column,
            value: token.lexeme.clone(),
            type_: classify_token(&token.kind),
            type_enum: format!("{:?}", token.kind),
        })
        .collect();

    let lexer_errors: Vec<String> = lex_result
        .errors
        .iter()
        .map(|error| {
            format!(
                "[词法错误] {}:{}: {}",
                error.position.line, error.position.column, error.message
            )
        })
        .collect();

    let (ast, parse_error, semantic_errors, quadruples, assembly) = if lex_result.errors.is_empty()
    {
        match easy_parser::parse_program_ast(&lex_result.tokens) {
            Ok(program) => {
                let ast_json = serde_json::to_value(&program).ok();
                let analysis = easy_analyzer::analyze(&program);
                let sem_msgs: Vec<String> = analysis
                    .semantic_errors
                    .iter()
                    .map(|e| format!("[语义错误] {}", e.message))
                    .collect();
                let quads: Vec<QuadrupleView> = analysis
                    .quadruples
                    .iter()
                    .enumerate()
                    .map(|(i, q)| QuadrupleView {
                        index: i,
                        op: q.op.clone(),
                        arg1: q.arg1.clone(),
                        arg2: q.arg2.clone(),
                        result: q.result.clone(),
                    })
                    .collect();
                // 目标代码生成依赖语义分析已通过（无语义错误）。
                let asm = if sem_msgs.is_empty() {
                    Some(easy_codegen::generate_asm(&analysis.quadruples))
                } else {
                    None
                };
                (ast_json, None, sem_msgs, quads, asm)
            }
            Err(error) => (None, Some(format!("{error}")), Vec::new(), Vec::new(), None),
        }
    } else {
        // 词法阶段已失败：跳过 parser，但用 parse_error 告知前端原因，
        // 避免出现"AST 不可用"却无解释。
        let explain = format!(
            "因 {} 个词法错误，已跳过语法与语义分析",
            lex_result.errors.len()
        );
        (None, Some(explain), Vec::new(), Vec::new(), None)
    };

    Json(AnalyzeResponse {
        tokens,
        ast,
        lexer_errors,
        parse_error,
        semantic_errors,
        quadruples,
        assembly,
    })
}

#[derive(Deserialize)]
struct RunRequest {
    source: String,
}

#[derive(Serialize)]
struct RunResponse {
    success: bool,
    assembly: Option<String>,
    #[serde(rename = "exitCode")]
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    error: Option<String>,
}

/// 编译源代码为目标代码，并在本机用 `as`（汇编）+ `ld`（链接）运行，
/// 用于课程设计中"输出目标代码（可汇编执行）"要求的演示。不依赖 gcc 或
/// 任何其他编译器/C 运行时——生成的 `.s` 含自持 `_start` 入口，`as`+`ld`
/// 产出的是静态链接的独立可执行文件。仅监听 127.0.0.1，且对执行加超时
/// 保护，避免死循环程序挂起服务进程。
async fn run(Json(req): Json<RunRequest>) -> Json<RunResponse> {
    let result = tokio::task::spawn_blocking(move || compile_and_run(&req.source))
        .await
        .unwrap_or_else(|e| RunResponse {
            success: false,
            assembly: None,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(format!("内部任务失败: {e}")),
        });
    Json(result)
}

fn compile_and_run(source: &str) -> RunResponse {
    let output = match easy_codegen::compile_source(source) {
        Ok(o) => o,
        Err(e) => {
            return RunResponse {
                success: false,
                assembly: None,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(e),
            }
        }
    };
    if !output.semantic_errors.is_empty() {
        return RunResponse {
            success: false,
            assembly: None,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(format!("存在语义错误，未生成目标代码：\n{}", output.semantic_errors.join("\n"))),
        };
    }
    let Some(asm) = output.assembly else {
        return RunResponse {
            success: false,
            assembly: None,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some("未能生成目标代码".to_string()),
        };
    };

    let dir = std::env::temp_dir().join("easy_server_run");
    if std::fs::create_dir_all(&dir).is_err() {
        return RunResponse {
            success: false,
            assembly: Some(asm),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some("无法创建临时目录".to_string()),
        };
    }
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let s_path = dir.join(format!("prog_{id}.s"));
    let o_path = dir.join(format!("prog_{id}.o"));
    let bin_path = dir.join(format!("prog_{id}"));
    if std::fs::write(&s_path, &asm).is_err() {
        return RunResponse {
            success: false,
            assembly: Some(asm),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some("无法写入汇编临时文件".to_string()),
        };
    }

    let assemble = Command::new("as").arg(&s_path).arg("-o").arg(&o_path).output();
    let assemble = match assemble {
        Ok(o) => o,
        Err(e) => {
            return RunResponse {
                success: false,
                assembly: Some(asm),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(format!("无法调用 as（请确认已安装 GNU binutils）：{e}")),
            }
        }
    };
    if !assemble.status.success() {
        return RunResponse {
            success: false,
            assembly: Some(asm),
            exit_code: None,
            stdout: String::new(),
            stderr: String::from_utf8_lossy(&assemble.stderr).to_string(),
            error: Some("汇编失败".to_string()),
        };
    }

    let link = Command::new("ld").arg(&o_path).arg("-o").arg(&bin_path).output();
    let link = match link {
        Ok(o) => o,
        Err(e) => {
            return RunResponse {
                success: false,
                assembly: Some(asm),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(format!("无法调用 ld（请确认已安装 GNU binutils）：{e}")),
            }
        }
    };
    if !link.status.success() {
        return RunResponse {
            success: false,
            assembly: Some(asm),
            exit_code: None,
            stdout: String::new(),
            stderr: String::from_utf8_lossy(&link.stderr).to_string(),
            error: Some("链接失败".to_string()),
        };
    }

    match run_with_timeout(&bin_path, Duration::from_secs(5)) {
        Ok((code, stdout, stderr)) => RunResponse {
            success: true,
            assembly: Some(asm),
            exit_code: code,
            stdout,
            stderr,
            error: if code.is_none() {
                Some("程序运行超时（5 秒）或被信号终止，已强制结束".to_string())
            } else {
                None
            },
        },
        Err(e) => RunResponse {
            success: false,
            assembly: Some(asm),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(format!("无法执行生成的可执行文件：{e}")),
        },
    }
}

/// 运行子进程并在超时后强制杀掉，避免死循环程序挂起演示服务器。
/// stdout/stderr 用独立线程持续读取，避免管道缓冲区写满导致子进程阻塞、
/// 从而被 `try_wait` 轮询误判为"超时"。
fn run_with_timeout(
    bin: &std::path::Path,
    timeout: Duration,
) -> std::io::Result<(Option<i32>, String, String)> {
    use std::io::Read;

    let mut child = Command::new(bin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout_pipe = child.stdout.take().expect("stdout 已被 piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr 已被 piped");
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    let code = status.and_then(|s| s.code());
    Ok((
        code,
        String::from_utf8_lossy(&stdout_bytes).to_string(),
        String::from_utf8_lossy(&stderr_bytes).to_string(),
    ))
}

fn classify_token(kind: &easy_lexer::TokenKind) -> String {
    use easy_lexer::TokenKind;

    match kind {
        TokenKind::Keyword(_) => "关键字".to_string(),
        TokenKind::Identifier => "标识符".to_string(),
        TokenKind::Number => "数字".to_string(),
        TokenKind::Assign
        | TokenKind::Plus
        | TokenKind::Minus
        | TokenKind::Star
        | TokenKind::Slash
        | TokenKind::EqualEqual
        | TokenKind::Greater
        | TokenKind::GreaterEqual
        | TokenKind::Less
        | TokenKind::LessEqual
        | TokenKind::NotEqual
        | TokenKind::Ampersand => "算符".to_string(),
        TokenKind::Semicolon | TokenKind::Colon | TokenKind::Comma => "分隔符".to_string(),
        TokenKind::LParen
        | TokenKind::RParen
        | TokenKind::LBrace
        | TokenKind::RBrace
        | TokenKind::LBracket
        | TokenKind::RBracket => "界符".to_string(),
        TokenKind::Arrow | TokenKind::Dot | TokenKind::DotDot => "特殊符号".to_string(),
        TokenKind::EndMarker => "结束符".to_string(),
    }
}

#[tokio::main]
async fn main() {
    // 允许任意源访问 /api/analyze，方便 file:// 双击 index.html 或自定义前端使用。
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(Any);

    let app = Router::new()
        .route("/", get(serve_index))
        .route("/api/analyze", post(analyze))
        .route("/api/run", post(run))
        .layer(cors);

    let addr = SocketAddr::from(([127, 0, 0, 1], 3000));
    println!("Server running at http://{}", addr);
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}