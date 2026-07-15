//! 语义分析器：遍历 AST，输出语义错误列表与四元式序列。
//!
//! 覆盖 PDF 强制规则（0.1-0.3, 1.1-1.5, 2.0-2.2, 3.1-3.5, 4.1, 5.0, 5.1）
//! 的全部静态语义检查，并对扩展规则做尽力而为的处理与 IR 生成。

use std::collections::HashMap;

use serde::Serialize;

use easy_parser::{
    BinaryOp, Block, ElseBranch, Expr, FunctionDecl, Program, Statement, TypeNode, UnaryOp,
};

use crate::ir::{IrBuilder, Quadruple, PLACEHOLDER};
use crate::symbol::{FunctionSig, SymbolTable, VarSymbol};
use crate::types::{from_node, Type};

#[derive(Debug, Clone, Serialize)]
pub struct SemanticError {
    pub message: String,
}

impl SemanticError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

/// 表达式求值结果：(类型, 操作数名)。
/// 操作数名是四元式中可被引用的字符串（标识符、临时变量、数字字面量）。
struct ExprValue {
    ty: Type,
    place: String,
}

impl ExprValue {
    fn new(ty: Type, place: impl Into<String>) -> Self {
        Self { ty, place: place.into() }
    }
    fn error() -> Self {
        Self { ty: Type::Error, place: PLACEHOLDER.to_string() }
    }
}

/// 函数级遍历状态：当前函数返回类型、循环嵌套深度。
struct LoopExprCtx {
    result_place: String,
    break_type: Option<Type>,
}

struct LoopLabels {
    /// 回到的标签：while/for 是 cond 标签；loop 是 body 起点标签。
    start: String,
    /// 跳出的标签：循环结构结束位置。
    end: String,
    /// 当前循环若是 `loop {}` 表达式，记录其在 `loop_exprs` 中的下标；
    /// `for/while` 推 None（不允许 `break <expr>`，且没有 result_place）。
    /// 该字段把 `loop_labels` 与 `loop_exprs` 两个栈的对应关系显式绑定，
    /// 避免 R3-1（内层 for/while 的 `break <expr>` 写到外层 loop 的 result_place）。
    loop_expr_index: Option<usize>,
}

struct FuncCtx {
    return_type: Type,
    loop_depth: usize,
    loop_exprs: Vec<LoopExprCtx>,
    loop_labels: Vec<LoopLabels>,
}

#[derive(Default)]
struct BorrowState {
    immutable: usize,
    mutable: usize,
}

pub struct Analyzer {
    table: SymbolTable,
    ir: IrBuilder,
    errors: Vec<SemanticError>,
    func_ctx: Option<FuncCtx>,
    borrow_scopes: Vec<HashMap<String, BorrowState>>,
    depth: usize,
    depth_overflow_reported: bool,
}

const MAX_ANALYZE_DEPTH: usize = 256;

impl Analyzer {
    pub fn new() -> Self {
        Self {
            table: SymbolTable::new(),
            ir: IrBuilder::new(),
            errors: Vec::new(),
            func_ctx: None,
            borrow_scopes: vec![HashMap::new()],
            depth: 0,
            depth_overflow_reported: false,
        }
    }

    fn depth_enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > MAX_ANALYZE_DEPTH {
            if !self.depth_overflow_reported {
                self.error(format!(
                    "嵌套层级超过上限 {}（D-16）",
                    MAX_ANALYZE_DEPTH
                ));
                self.depth_overflow_reported = true;
            }
            return false;
        }
        true
    }

    fn depth_leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    pub fn finish(self) -> (Vec<SemanticError>, Vec<Quadruple>) {
        (self.errors, self.ir.quads)
    }

    fn error(&mut self, msg: impl Into<String>) {
        self.errors.push(SemanticError::new(msg));
    }

    fn validate_type(&mut self, ty: &Type, context: impl AsRef<str>) {
        match ty {
            Type::Array { element, length } => {
                if *length == 0 {
                    self.error(format!(
                        "{} array length must be a positive integer constant, got 0 (rule 8.1)",
                        context.as_ref()
                    ));
                }
                self.validate_type(element, context);
            }
            Type::Ref { inner, .. } => self.validate_type(inner, context),
            Type::Tuple { elements } => {
                for element in elements {
                    self.validate_type(element, context.as_ref());
                }
            }
            _ => {}
        }
    }

    fn push_scope(&mut self) {
        self.table.push_scope();
        self.borrow_scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.table.pop_scope();
        if self.borrow_scopes.len() > 1 {
            self.borrow_scopes.pop();
        }
    }

    fn register_borrow(&mut self, name: &str, mutable: bool) {
        let existing_immutable = self
            .borrow_scopes
            .iter()
            .map(|scope| scope.get(name).map(|state| state.immutable).unwrap_or(0))
            .sum::<usize>();
        let existing_mutable = self
            .borrow_scopes
            .iter()
            .map(|scope| scope.get(name).map(|state| state.mutable).unwrap_or(0))
            .sum::<usize>();

        if mutable {
            if existing_immutable > 0 || existing_mutable > 0 {
                self.error(format!(
                    "不能在已有引用存在时创建变量 `{}` 的可变引用（规则 6.3）",
                    name
                ));
            }
        } else if existing_mutable > 0 {
            self.error(format!(
                "不能在可变引用存在时创建变量 `{}` 的其他引用（规则 6.3）",
                name
            ));
        }

        if let Some(scope) = self.borrow_scopes.last_mut() {
            let state = scope.entry(name.to_string()).or_default();
            if mutable {
                state.mutable += 1;
            } else {
                state.immutable += 1;
            }
        }
    }

    // ------------------------------------------------------------------
    // 程序与函数
    // ------------------------------------------------------------------

    pub fn analyze_program(&mut self, program: &Program) {
        // 先收集所有函数签名（支持前向调用）。
        // 重复定义保留首次签名；后续同名函数标记跳过，避免 IR 中出现两份同名 FUNC/END_FUNC。
        let mut skip = vec![false; program.functions.len()];
        for (i, f) in program.functions.iter().enumerate() {
            let sig = self.build_function_sig(f);
            if self.table.lookup_function(&sig.name).is_some() {
                self.error(format!("函数 `{}` 重复定义", sig.name));
                skip[i] = true;
            } else {
                self.table.declare_function(sig);
            }
        }
        for (i, f) in program.functions.iter().enumerate() {
            if skip[i] {
                continue;
            }
            self.analyze_function(f);
        }

        // D-8：要求存在 main 函数（参数为空，返回 Unit 或 i32）。
        let main_sig = self.table.lookup_function("main").cloned();
        match main_sig {
            None => self.error("缺少 main 函数：程序必须存在 `fn main()` 入口".to_string()),
            Some(sig) => {
                if !sig.params.is_empty() {
                    self.error("main 函数不能有参数".to_string());
                }
                if !matches!(sig.return_type, Type::Unit | Type::I32 | Type::Error) {
                    self.error(format!(
                        "main 函数返回类型必须为 () 或 i32，实际为 {}",
                        sig.return_type.display()
                    ));
                }
            }
        }
    }

    fn build_function_sig(&self, f: &FunctionDecl) -> FunctionSig {
        let params = f
            .params
            .iter()
            .map(|b| {
                let ty = b.ty.as_ref().map(from_node).unwrap_or(Type::Error);
                (b.name.clone(), ty, b.mutable)
            })
            .collect::<Vec<_>>();
        let return_type = f
            .return_type
            .as_ref()
            .map(from_node)
            .unwrap_or(Type::Unit);
        FunctionSig {
            name: f.name.clone(),
            params,
            return_type,
        }
    }

    fn analyze_function(&mut self, f: &FunctionDecl) {
        // 形参类型缺失（语法已保证带类型，但稳妥防御）
        for p in &f.params {
            if p.ty.is_none() {
                self.error(format!("函数 `{}` 形参 `{}` 缺少类型", f.name, p.name));
            }
        }

        // 形参重名检查：保留首次出现的形参，重名仅报错并跳过其 PARAM_DECL / declare。
        let mut seen_param_names = std::collections::HashSet::new();
        let mut param_skip = vec![false; f.params.len()];
        for (i, p) in f.params.iter().enumerate() {
            if !seen_param_names.insert(p.name.clone()) {
                self.error(format!("函数 `{}` 形参 `{}` 重名", f.name, p.name));
                param_skip[i] = true;
            }
            // R6-1：与 R3-5（`gen_let` 中变量名与函数同名）的检查保持一致。
            // 形参声明同样会让 `gen_identifier` / `gen_call` 走不同分支，
            // 形参名与既有函数名同名会引发调用 vs 取值的解析二义性。
            if self.table.lookup_function(&p.name).is_some() {
                self.error(format!(
                    "形参 `{}` 与现有函数同名，可能导致调用 vs 取值的解析二义性",
                    p.name
                ));
            }
        }

        let sig = self
            .table
            .lookup_function(&f.name)
            .cloned()
            .expect("函数签名应已登记");
        let return_type = sig.return_type.clone();
        self.validate_type(&return_type, format!("function `{}` return type", f.name));
        for (pname, pty, _) in &sig.params {
            self.validate_type(pty, format!("function `{}` parameter `{}` type", f.name, pname));
        }

        // 生成函数头
        self.ir.emit("FUNC", &f.name, PLACEHOLDER, PLACEHOLDER);
        for (i, (pname, pty, pmut)) in sig.params.iter().enumerate() {
            if param_skip[i] {
                continue;
            }
            // R5-4: PARAM_DECL 第四元用于携带 `mut` 标记。
            // 之前一律填占位符 `_`，下游解释器无法区分 `fn f(mut a, b)` 与 `fn f(a, b)`。
            let mut_marker = if *pmut { "mut" } else { PLACEHOLDER };
            self.ir
                .emit("PARAM_DECL", pname.clone(), pty.display(), mut_marker);
        }

        // 进入函数作用域，登记形参
        self.push_scope();
        for (i, (pname, pty, pmut)) in sig.params.iter().enumerate() {
            if param_skip[i] {
                continue;
            }
            self.table.declare(VarSymbol::new(
                pname.clone(),
                pty.clone(),
                *pmut,
                true,
            ));
        }

        // 进入函数级上下文
        let prev = self.func_ctx.replace(FuncCtx {
            return_type: return_type.clone(),
            loop_depth: 0,
            loop_exprs: Vec::new(),
            loop_labels: Vec::new(),
        });

        // 函数体（不再额外 push_scope，因为形参与本块同作用域）
        for stmt in &f.body.statements {
            self.gen_stmt(stmt);
        }
        // 末尾表达式（rule 7.2）：等价 return
        if let Some(tail) = &f.body.tail {
            // D-12：与显式 return 同源的局部引用拦截。
            if let Expr::Unary { op: UnaryOp::Ref | UnaryOp::RefMut, expr: inner } = tail.as_ref() {
                if let Expr::Identifier { name } = inner.as_ref() {
                    if self.table.lookup(name).is_some() {
                        self.error(format!(
                            "返回局部变量 `{}` 的引用：变量在函数返回后即销毁（D-12）",
                            name
                        ));
                    }
                }
            }
            let v = self.gen_expr(tail);
            if !v.ty.compatible(&return_type) && v.ty.is_known() && return_type.is_known() {
                self.error(format!(
                    "函数 `{}` 末尾表达式类型 {} 与返回类型 {} 不一致",
                    f.name,
                    v.ty.display(),
                    return_type.display()
                ));
            }
            self.ir.emit("RETURN", v.place, PLACEHOLDER, PLACEHOLDER);
        } else {
            // 无尾表达式时始终发射 RETURN 作为函数终结子，便于下游解释/翻译。
            // R3-3：若函数声明非 Unit 且函数体最后一条语句也不是显式 return，
            // 说明存在 fall-through 路径而无返回值。这里做最朴素的"末尾静态检查"
            // （非完整控制流分析）：仅当 body.statements 末尾不是 Statement::Return
            // 时报错，避免漏掉 `fn main()->i32 { let a:i32 = 1; }` 这种情况。
            let last_is_return =
                matches!(f.body.statements.last(), Some(Statement::Return { .. }));
            if !matches!(return_type, Type::Unit) && !last_is_return {
                self.error(format!(
                    "函数 `{}` 声明返回类型 {}，但函数体无 return 或尾表达式（规则 1.5）",
                    f.name,
                    return_type.display()
                ));
            }
            // D-3：仅当末尾不是显式 return 时才发射兜底 RETURN，避免不可达 IR。
            if !last_is_return {
                self.ir
                    .emit("RETURN", PLACEHOLDER, PLACEHOLDER, PLACEHOLDER);
            }
        }

        self.check_current_scope_uninferred();
        self.func_ctx = prev;
        self.pop_scope();
        self.ir.emit("END_FUNC", &f.name, PLACEHOLDER, PLACEHOLDER);
    }

    // ------------------------------------------------------------------
    // 语句
    // ------------------------------------------------------------------

    fn gen_stmt(&mut self, stmt: &Statement) {
        match stmt {
            Statement::Empty => {}
            Statement::Let { binding, init } => self.gen_let(binding, init.as_deref()),
            Statement::Assign { target, value } => self.gen_assign(target, value),
            Statement::Expr { expr } => {
                self.gen_expr(expr);
            }
            Statement::Return { value } => self.gen_return(value.as_deref()),
            Statement::While { condition, body } => self.gen_while(condition, body),
            Statement::For { binding, iterable, body } => self.gen_for(binding, iterable, body),
            Statement::Break { value } => self.gen_break(value.as_deref()),
            Statement::Continue => self.gen_continue(),
        }
    }

    fn gen_let(&mut self, binding: &easy_parser::Binding, init: Option<&Expr>) {
        // R3-5：变量名与既有函数名同名会导致 `gen_identifier` 与 `gen_call`
        // 走不同分支（一个查变量表、一个查函数表），产生调用/取值二义性。
        // 在 let 处报警告，让用户改名。
        if self.table.lookup_function(&binding.name).is_some() {
            self.error(format!(
                "变量名 `{}` 与现有函数同名，可能导致调用 vs 取值的解析二义性",
                binding.name
            ));
        }

        // 声明类型
        let declared_ty = binding.ty.as_ref().map(from_node);
        if let Some(ty) = &declared_ty {
            self.validate_type(ty, format!("variable `{}` declared type", binding.name));
        }

        let (final_ty, initialized) = if let Some(expr) = init {
            let v = self.gen_expr(expr);
            let init_ty = v.ty.clone();
            let ty = match (&declared_ty, &init_ty) {
                (Some(decl), expr_ty) => {
                    if !decl.compatible(expr_ty)
                        && decl.is_known()
                        && expr_ty.is_known()
                    {
                        // 专门化报错，避免错误信息出现 <类型错误> / <函数> 等内部占位。
                        let msg = match (decl, expr_ty) {
                            (
                                Type::Array { length: l1, .. },
                                Type::Array { length: l2, .. },
                            ) if l1 != l2 => format!(
                                "变量 `{}` 数组长度不匹配：声明长度 {}，初始化长度 {}（规则 8.2）",
                                binding.name, l1, l2
                            ),
                            (_, Type::Function) => format!(
                                "变量 `{}` 用函数 `{}` 作为初始化表达式：函数不能直接用作值（应加 `()` 调用）",
                                binding.name, v.place
                            ),
                            _ => format!(
                                "变量 `{}` 声明类型 {} 与初始化表达式类型 {} 不匹配",
                                binding.name,
                                decl.display(),
                                expr_ty.display()
                            ),
                        };
                        self.error(msg);
                    }
                    decl.clone()
                }
                (None, expr_ty) => {
                    // 类型推断（rule 2.3）。D-5：仅当 Unit 来源于函数调用时报错，
                    // 允许 `let x = ();` / `let x = {};` 这类合法的 Unit 字面量。
                    if matches!(expr_ty, Type::Unit) && matches!(init, Some(Expr::Call { .. })) {
                        self.error(format!(
                            "无法用 `()` 初始化变量 `{}`：函数无返回值不可作为表达式（规则 3.5）",
                            binding.name
                        ));
                        Type::Error
                    } else if matches!(expr_ty, Type::Function) {
                        // D-7：禁止把函数项绑定到变量（无函数指针 / 函数项类型）。
                        self.error(format!(
                            "不能把函数 `{}` 作值绑定（应加 `()` 调用）（规则 3.5）",
                            v.place
                        ));
                        Type::Error
                    } else if matches!(init, Some(Expr::Array { elements }) if elements.is_empty()) {
                        self.error(format!(
                            "empty array literal cannot infer element type or positive length for variable `{}` (rule 8.2)",
                            binding.name
                        ));
                        Type::Error
                    } else {
                        expr_ty.clone()
                    }
                }
            };
            // 发出赋值四元式
            self.ir.emit("=", v.place, PLACEHOLDER, &binding.name);
            (ty, true)
        } else {
            // 无初始化
            let ty = declared_ty.unwrap_or(Type::Unknown);
            (ty, false)
        };

        self.table.declare(VarSymbol::new(
            binding.name.clone(),
            final_ty,
            binding.mutable,
            initialized,
        ));
    }

    fn gen_assign(&mut self, target: &Expr, value: &Expr) {
        // 仅强制规则要求支持的 LHS：标识符。
        // 其他 LHS（解引用 / 索引 / 字段）做基础检查后尽力生成 IR。
        let value_val = self.gen_expr(value);

        match target {
            Expr::Identifier { name } => {
                // 先复制需要的字段，避免借用冲突
                let info = self
                    .table
                    .lookup(name)
                    .map(|s| (s.ty.clone(), s.mutable, s.initialized));
                let Some((cur_ty, mutable, initialized)) = info else {
                    self.error(format!("变量 `{}` 未声明（规则 2.2）", name));
                    return;
                };

                // 不可变变量第二次赋值（规则 6.1）
                if initialized && !mutable {
                    self.error(format!(
                        "不可变变量 `{}` 不能再次赋值（规则 6.1）",
                        name
                    ));
                }

                // 类型匹配
                let new_ty = if cur_ty.is_known() {
                    if !cur_ty.compatible(&value_val.ty) && value_val.ty.is_known() {
                        self.error(format!(
                            "变量 `{}` 类型 {} 与表达式类型 {} 不匹配（规则 2.2）",
                            name,
                            cur_ty.display(),
                            value_val.ty.display()
                        ));
                    }
                    cur_ty
                } else {
                    // 之前类型未知，本次赋值确定类型。
                    // D-5：仅当 Unit 来源于函数调用时报错。
                    if matches!(value_val.ty, Type::Unit) && matches!(value, Expr::Call { .. }) {
                        self.error(format!(
                            "无法用 `()` 初始化变量 `{}`：函数无返回值不可作为表达式",
                            name
                        ));
                        Type::Error
                    } else {
                        value_val.ty.clone()
                    }
                };

                if let Some(sym) = self.table.lookup_mut(name) {
                    sym.ty = new_ty;
                    sym.initialized = true;
                }
                self.ir.emit("=", value_val.place, PLACEHOLDER, name);
            }
            Expr::Unary { op: UnaryOp::Deref, expr } => {
                // 通过引用赋值（规则 6.4）
                let inner = self.gen_expr(expr);
                match &inner.ty {
                    Type::Ref { mutable: true, inner: pointee } => {
                        // 修复 BUG 3：之前只校验"是可变引用"，未比较被指向类型与右值类型。
                        // 现在补 `*p = v` 中 v 类型与 *p 类型的兼容性检查（规则 2.2）。
                        if pointee.is_known()
                            && value_val.ty.is_known()
                            && !pointee.compatible(&value_val.ty)
                        {
                            self.error(format!(
                                "解引用赋值目标类型 {} 与表达式类型 {} 不匹配（规则 2.2）",
                                pointee.display(),
                                value_val.ty.display()
                            ));
                        }
                        self.ir.emit("*=", value_val.place, PLACEHOLDER, inner.place);
                    }
                    Type::Ref { mutable: false, .. } => {
                        self.error("不能通过不可变引用修改数据（规则 6.4）".to_string());
                    }
                    other if other.is_known() => {
                        self.error(format!(
                            "无法解引用非引用类型 {}（规则 6.4）",
                            other.display()
                        ));
                    }
                    _ => {}
                }
            }
            Expr::Index { base, index } => {
                // BUG B-2：原实现走 `gen_expr(target)` 读出 a[i] 到 temp，
                // 然后 `= value _ temp`，数组本体从不被写。
                // 修复 1：分别求 base 与 index 的 place，并用新操作码 `[]=` 直接写回。
                // 修复 BUG 1（嵌套）：当 base 自身是 Index/Field/Deref 时，
                // `[]=` 只改了临时副本（如 `INDEX a 0 t1`、`[]= v 1 t1`），父级未被更新。
                // 通过 `write_back_to_parent` 把修改后的临时值递归回写到祖先链。
                if let Some(name) = root_identifier(target) {
                    if let Some(sym) = self.table.lookup(name) {
                        if !sym.mutable {
                            self.error(format!(
                                "不可变变量 `{}` 的元素不能被赋值（规则 8.3）",
                                name
                            ));
                        }
                    }
                }
                let base_v = self.gen_expr(base);
                let idx_v = self.gen_expr(index);
                if idx_v.ty.is_known() && !idx_v.ty.is_integer() {
                    self.error(format!(
                        "数组下标类型 {} 不是整数（规则 8.3）",
                        idx_v.ty.display()
                    ));
                }
                let mut oob = false;
                let elem_ty = match &base_v.ty {
                    Type::Array { element, length } => {
                        oob = self.check_array_static_oob(base, index, *length);
                        (**element).clone()
                    }
                    Type::Error => Type::Error,
                    other if other.is_known() => {
                        self.error(format!(
                            "类型 {} 不可索引（规则 8.3）",
                            other.display()
                        ));
                        Type::Error
                    }
                    _ => Type::Error,
                };
                if elem_ty.is_known()
                    && value_val.ty.is_known()
                    && !elem_ty.compatible(&value_val.ty)
                {
                    self.error(format!(
                        "赋值目标类型 {} 与表达式类型 {} 不匹配（规则 2.2）",
                        elem_ty.display(),
                        value_val.ty.display()
                    ));
                }
                // D-4：静态越界后不发射写下标 IR。
                if !oob {
                    self.ir
                        .emit("[]=", value_val.place, idx_v.place, base_v.place.clone());
                    if is_place_chain(base) {
                        self.write_back_to_parent(base, base_v.place);
                    }
                }
            }
            Expr::Field { base, field } => {
                // BUG B-3：与 B-2 同根。原实现把 a.n 读到 temp 后写入 temp，元组本体未被改。
                // 修复 BUG 2：当 base 自身是 Index/Field/Deref 时，递归把修改后的元组写回。
                if let Some(name) = root_identifier(target) {
                    if let Some(sym) = self.table.lookup(name) {
                        if !sym.mutable {
                            self.error(format!(
                                "不可变变量 `{}` 的元素不能被赋值（规则 9.3）",
                                name
                            ));
                        }
                    }
                }
                let base_v = self.gen_expr(base);
                let idx = match field.parse::<usize>() {
                    Ok(i) => Some(i),
                    Err(_) => {
                        self.error(format!(
                            "元组字段 `{}` 不是合法整数下标（规则 9.3）",
                            field
                        ));
                        None
                    }
                };
                let elem_ty = match (&base_v.ty, idx) {
                    (Type::Tuple { elements }, Some(i)) => {
                        if i >= elements.len() {
                            self.error(format!(
                                "元组下标 {} 越界，合法范围 [0,{})（规则 9.3）",
                                i,
                                elements.len()
                            ));
                            Type::Error
                        } else {
                            elements[i].clone()
                        }
                    }
                    (Type::Error, _) => Type::Error,
                    (other, _) if other.is_known() => {
                        self.error(format!(
                            "类型 {} 不支持点字段访问（规则 9.3）",
                            other.display()
                        ));
                        Type::Error
                    }
                    _ => Type::Error,
                };
                if elem_ty.is_known()
                    && value_val.ty.is_known()
                    && !elem_ty.compatible(&value_val.ty)
                {
                    self.error(format!(
                        "赋值目标类型 {} 与表达式类型 {} 不匹配（规则 2.2）",
                        elem_ty.display(),
                        value_val.ty.display()
                    ));
                }
                self.ir
                    .emit(".=", value_val.place, field.to_string(), base_v.place.clone());
                if is_place_chain(base) {
                    self.write_back_to_parent(base, base_v.place);
                }
            }
            _ => {
                self.error("赋值语句左侧不是合法左值".to_string());
            }
        }
    }

    /// 把已经写入到 `modified_place`（即 `target` 求值得到的临时副本）的新值
    /// 递归回写到 `target` 的祖先链。仅用于 Index/Field/Deref 的嵌套左值，
    /// 修复 BUG 1（嵌套数组下标赋值）与 BUG 2（嵌套元组字段赋值）。
    ///
    /// 例：`a[0][1] = 9` 中，gen_assign 的 Index 分支已经发出
    ///   INDEX a 0 t1          ; t1 = a[0]  （副本）
    ///   []= 9 1 t1            ; t1[1] = 9
    /// 然后用 `write_back_to_parent(base=Index{a,0}, modified=t1)` 续接：
    ///   []= t1 0 a            ; a[0] = t1  （把修改写回原数组）
    /// 三层及以上同理递归。
    fn write_back_to_parent(&mut self, target: &Expr, modified_place: String) {
        match target {
            Expr::Index { base, index } => {
                let base_v = self.gen_expr(base);
                let idx_v = self.gen_expr(index);
                self.ir
                    .emit("[]=", modified_place, idx_v.place, base_v.place.clone());
                if is_place_chain(base) {
                    self.write_back_to_parent(base, base_v.place);
                }
            }
            Expr::Field { base, field } => {
                let base_v = self.gen_expr(base);
                self.ir
                    .emit(".=", modified_place, field.to_string(), base_v.place.clone());
                if is_place_chain(base) {
                    self.write_back_to_parent(base, base_v.place);
                }
            }
            Expr::Unary { op: UnaryOp::Deref, expr } => {
                let inner = self.gen_expr(expr);
                self.ir.emit("*=", modified_place, PLACEHOLDER, inner.place);
            }
            _ => {}
        }
    }

    fn gen_return(&mut self, value: Option<&Expr>) {
        // 规则 1.5：返回值类型必须匹配
        let expected = self
            .func_ctx
            .as_ref()
            .map(|c| c.return_type.clone())
            .unwrap_or(Type::Unit);

        match value {
            Some(expr) => {
                // D-12：拦截"返回局部引用"——朴素版只识别 `return &x;` / `return &mut x;`
                // 这两种直接形式（x 必须是当前函数本地的标识符，非 ref 类型参数透传）。
                if let Expr::Unary { op: UnaryOp::Ref | UnaryOp::RefMut, expr: inner } = expr {
                    if let Expr::Identifier { name } = inner.as_ref() {
                        if self.table.lookup(name).is_some() {
                            self.error(format!(
                                "返回局部变量 `{}` 的引用：变量在函数返回后即销毁（D-12）",
                                name
                            ));
                        }
                    }
                }
                let v = self.gen_expr(expr);
                if !expected.compatible(&v.ty) && v.ty.is_known() && expected.is_known() {
                    if matches!(expected, Type::Unit) {
                        self.error(format!(
                            "函数无返回类型，return 不能带表达式（实际类型 {}，规则 1.5）",
                            v.ty.display()
                        ));
                    } else {
                        self.error(format!(
                            "return 表达式类型 {} 与函数声明返回类型 {} 不一致（规则 1.5）",
                            v.ty.display(),
                            expected.display()
                        ));
                    }
                }
                self.ir.emit("RETURN", v.place, PLACEHOLDER, PLACEHOLDER);
            }
            None => {
                if !matches!(expected, Type::Unit) {
                    self.error(format!(
                        "函数声明返回类型 {}，return 必须带表达式（规则 1.5）",
                        expected.display()
                    ));
                }
                self.ir
                    .emit("RETURN", PLACEHOLDER, PLACEHOLDER, PLACEHOLDER);
            }
        }
    }

    fn gen_while(&mut self, condition: &Expr, body: &Block) {
        let label_start = self.ir.new_label();
        let label_end = self.ir.new_label();
        self.ir.emit_label(&label_start);
        let cond = self.gen_expr(condition);
        self.check_condition_type(&cond.ty, "while");
        // D-9：条件类型不合法时仍生成循环骨架以保持 IR 完整，但不发 IF_FALSE
        // 以避免占位符 cond 槽位。下游解释器将解读为"循环已死"（缺出口），
        // 但语义阶段诊断已经报告。
        let cond_ok = matches!(cond.ty, Type::Bool) || !cond.ty.is_known();
        if cond_ok {
            self.ir.emit_if_false(&cond.place, &label_end);
        }

        if let Some(ctx) = self.func_ctx.as_mut() {
            ctx.loop_depth += 1;
            ctx.loop_labels.push(LoopLabels {
                start: label_start.clone(),
                end: label_end.clone(),
                loop_expr_index: None,
            });
        }
        self.gen_block_stmt(body);
        if let Some(ctx) = self.func_ctx.as_mut() {
            ctx.loop_depth -= 1;
            ctx.loop_labels.pop();
        }

        self.ir.emit_goto(&label_start);
        self.ir.emit_label(&label_end);
    }

    fn gen_for(&mut self, binding: &easy_parser::Binding, iterable: &Expr, body: &Block) {
        // 仅支持 a..b 形式（规则 5.2）。
        let (start_ty, start_place, end_place) = match iterable {
            Expr::Binary { left, op: BinaryOp::Range, right } => {
                let l = self.gen_expr(left);
                let r = self.gen_expr(right);
                if l.ty.is_known() && !l.ty.is_integer() {
                    self.error(format!(
                        "for 迭代结构起点类型 {} 不是整数（规则 5.2）",
                        l.ty.display()
                    ));
                }
                if r.ty.is_known() && !r.ty.is_integer() {
                    self.error(format!(
                        "for 迭代结构终点类型 {} 不是整数（规则 5.2）",
                        r.ty.display()
                    ));
                }
                (Type::I32, l.place, r.place)
            }
            other => {
                // BUG B-5：错误恢复——只报错并保留循环变量声明 + 走一遍循环体语义检查，
                // 不发射任何 for 骨架 IR，避免出现 `= _ _ i` / `< i _ t` 等含占位的语义错误代码。
                let v = self.gen_expr(other);
                // 修复 BUG 4：PDF 规则 8.2 允许数组作为可迭代结构。
                // 当被迭代对象是 `Type::Array { element, length }` 时走数组循环路径：
                //   i = 0; L_start: t = i < length; IF_FALSE t L_end;
                //   x = arr[i]; <body>; L_cont: i = i+1; goto L_start; L_end:
                // length 在编译期已知，直接以字面量嵌入；
                // 数组本体由 `gen_expr` 求值后用 `v.place` 作为 INDEX 的源。
                if let Type::Array { element, length } = v.ty.clone() {
                    let elem_ty = (*element).clone();
                    let length = length;
                    if let Some(node) = &binding.ty {
                        let declared = from_node(node);
                        self.validate_type(
                            &declared,
                            format!("for loop variable `{}` annotated type", binding.name),
                        );
                        if declared.is_known()
                            && elem_ty.is_known()
                            && !declared.compatible(&elem_ty)
                        {
                            self.error(format!(
                                "for 循环变量 `{}` 注解类型 {} 与数组元素类型 {} 不一致（规则 5.2）",
                                binding.name,
                                declared.display(),
                                elem_ty.display()
                            ));
                        }
                    }
                    self.push_scope();
                    self.table.declare(VarSymbol::new(
                        binding.name.clone(),
                        elem_ty,
                        binding.mutable,
                        true,
                    ));
                    let idx_var = self.ir.new_temp();
                    let label_start = self.ir.new_label();
                    let label_cont = self.ir.new_label();
                    let label_end = self.ir.new_label();
                    self.ir.emit("=", "0".to_string(), PLACEHOLDER, &idx_var);
                    self.ir.emit_label(&label_start);
                    let t = self.ir.new_temp();
                    self.ir
                        .emit("<", idx_var.clone(), length.to_string(), &t);
                    self.ir.emit_if_false(&t, &label_end);
                    // 每轮把 arr[i] 写入循环变量
                    self.ir
                        .emit("INDEX", v.place.clone(), idx_var.clone(), &binding.name);
                    if let Some(ctx) = self.func_ctx.as_mut() {
                        ctx.loop_depth += 1;
                        ctx.loop_labels.push(LoopLabels {
                            start: label_cont.clone(),
                            end: label_end.clone(),
                            loop_expr_index: None,
                        });
                    }
                    self.gen_block_stmt(body);
                    if let Some(ctx) = self.func_ctx.as_mut() {
                        ctx.loop_depth -= 1;
                        ctx.loop_labels.pop();
                    }
                    self.ir.emit_label(&label_cont);
                    let t2 = self.ir.new_temp();
                    self.ir
                        .emit("+", idx_var.clone(), "1".to_string(), &t2);
                    self.ir.emit("=", t2, PLACEHOLDER, &idx_var);
                    self.ir.emit_goto(&label_start);
                    self.ir.emit_label(&label_end);
                    self.pop_scope();
                    return;
                }
                self.error(format!(
                    "for 迭代结构必须是范围 `a..b` 或数组（实际类型 {}）",
                    v.ty.display()
                ));
                self.push_scope();
                let declared = binding
                    .ty
                    .as_ref()
                    .map(from_node)
                    .unwrap_or(Type::Error);
                self.table.declare(VarSymbol::new(
                    binding.name.clone(),
                    declared,
                    binding.mutable,
                    true,
                ));
                // 进入"伪循环"上下文：loop_depth 自增确保 body 中的 break/continue
                // 不被误报为"循环外"，但不入栈 loop_labels（也不发跳转 IR）。
                if let Some(ctx) = self.func_ctx.as_mut() {
                    ctx.loop_depth += 1;
                }
                for s in &body.statements {
                    self.gen_stmt(s);
                }
                if let Some(tail) = &body.tail {
                    self.gen_expr(tail);
                }
                if let Some(ctx) = self.func_ctx.as_mut() {
                    ctx.loop_depth -= 1;
                }
                self.check_current_scope_uninferred();
                self.pop_scope();
                return;
            }
        };

        // 用户在循环变量上写了显式类型注解时，与迭代起点类型一致性校验
        // （之前实现完全忽略 binding.ty，导致 `for i:[i32;3] in 0..3` 被静默吞掉）
        if let Some(node) = &binding.ty {
            let declared = from_node(node);
            self.validate_type(
                &declared,
                format!("for loop variable `{}` annotated type", binding.name),
            );
            if declared.is_known()
                && start_ty.is_known()
                && !declared.compatible(&start_ty)
            {
                self.error(format!(
                    "for 循环变量 `{}` 注解类型 {} 与迭代结构元素类型 {} 不一致（规则 5.2）",
                    binding.name,
                    declared.display(),
                    start_ty.display()
                ));
            }
        }

        self.push_scope();
        // 循环变量
        self.table.declare(VarSymbol::new(
            binding.name.clone(),
            start_ty.clone(),
            binding.mutable,
            true,
        ));
        // BUG B-1：单一 label_start 同时充当"条件入口"与 continue 目标，
        // 会让 continue 跳过自增 `i = i + 1`，导致 for 循环体 continue 死循环。
        // 修复：拆出独立的 label_cont 位于自增之前，continue 跳到 label_cont，
        // label_start 仍是条件检查入口。
        let label_start = self.ir.new_label();
        let label_cont = self.ir.new_label();
        let label_end = self.ir.new_label();
        // i = start
        self.ir.emit("=", start_place, PLACEHOLDER, &binding.name);
        self.ir.emit_label(&label_start);
        // t = i < end
        let t = self.ir.new_temp();
        self.ir.emit("<", binding.name.clone(), end_place, &t);
        self.ir.emit_if_false(&t, &label_end);
        if let Some(ctx) = self.func_ctx.as_mut() {
            ctx.loop_depth += 1;
            ctx.loop_labels.push(LoopLabels {
                start: label_cont.clone(),
                end: label_end.clone(),
                loop_expr_index: None,
            });
        }
        self.gen_block_stmt(body);
        if let Some(ctx) = self.func_ctx.as_mut() {
            ctx.loop_depth -= 1;
            ctx.loop_labels.pop();
        }
        // L_cont: i = i + 1; goto L_start
        self.ir.emit_label(&label_cont);
        let t2 = self.ir.new_temp();
        self.ir
            .emit("+", binding.name.clone(), "1".to_string(), &t2);
        self.ir.emit("=", t2, PLACEHOLDER, &binding.name);
        self.ir.emit_goto(&label_start);
        self.ir.emit_label(&label_end);
        self.pop_scope();
    }

    fn gen_break(&mut self, value: Option<&Expr>) {
        let in_loop = self
            .func_ctx
            .as_ref()
            .map(|c| c.loop_depth > 0)
            .unwrap_or(false);
        if !in_loop {
            self.error("`break` 必须位于循环体内（规则 5.4）".to_string());
        }

        // 先在不可变借用下取出当前栈顶 LoopLabels 的 end / loop_expr_index，
        // 再独立求值 break 表达式（求值期间会再次借用 self），最后写入。
        // 这样确保 `loop_labels.last()` 与 `loop_exprs[idx]` 指向同一循环结构，
        // 修复 R3-1（嵌套 for-in-loop 时 break-value 窜入外层 loop 的 result_place）。
        let (end_label, loop_expr_index) = self
            .func_ctx
            .as_ref()
            .and_then(|c| c.loop_labels.last())
            .map(|l| (l.end.clone(), l.loop_expr_index))
            .unwrap_or_else(|| (PLACEHOLDER.to_string(), None));

        let v = value.map(|e| self.gen_expr(e));

        // 区分 4 种情形：
        //   (1) 无值 break  在 loop {} 内   → 把 break_type 视为 Unit 参与一致性检查
        //   (2) 无值 break  在 for/while 内 → 正常 break，不影响 loop 表达式类型推断
        //   (3) 带值 break  在 loop {} 内   → 写 result_place 并参与类型推断
        //   (4) 带值 break  在 for/while 内 → 报错：`break <expr>` 仅 loop 支持
        // R5-2: `break <function_name>;` —— 函数项不能作为 break 表达式值。
        // 在写入 break_type 前直接报错并把 v.ty 置为 Type::Error，
        // 防止 Type::Function 随 break_type 渗入 loop 表达式类型推断，
        // 进而落入变量表（如 `let x = loop { break g; };` 让 x: Function）。
        let v = match v {
            Some(mut vv) if matches!(vv.ty, Type::Function) => {
                self.error(format!(
                    "`break` 表达式不能是函数名 `{}`（请加 `()` 调用，规则 5.2）",
                    vv.place
                ));
                vv.ty = Type::Error;
                Some(vv)
            }
            other => other,
        };

        let arg = match (&v, loop_expr_index) {
            // (3) loop {} 带值 break
            (Some(v), Some(idx)) => {
                let mut type_error: Option<(Type, Type)> = None;
                if let Some(ctx) =
                    self.func_ctx.as_mut().and_then(|fc| fc.loop_exprs.get_mut(idx))
                {
                    match &ctx.break_type {
                        Some(ty) if ty.is_known() && v.ty.is_known() && !ty.compatible(&v.ty) => {
                            type_error = Some((ty.clone(), v.ty.clone()));
                        }
                        None => ctx.break_type = Some(v.ty.clone()),
                        _ => {}
                    }
                }
                let result_place = self
                    .func_ctx
                    .as_ref()
                    .and_then(|fc| fc.loop_exprs.get(idx))
                    .map(|c| c.result_place.clone());
                let has_type_error = type_error.is_some();
                if let Some((expected, actual)) = type_error {
                    self.error(format!(
                        "loop 表达式多个 break 类型不一致：{} vs {}（规则 7.4）",
                        expected.display(),
                        actual.display()
                    ));
                }
                if !has_type_error {
                    if let Some(rp) = result_place {
                        self.ir.emit("=", v.place.clone(), PLACEHOLDER, rp);
                    }
                }
                v.place.clone()
            }
            // (4) for/while 内 `break <expr>;` —— PDF 仅允许在 loop 表达式内
            (Some(v), None) => {
                if in_loop {
                    self.error(
                        "`break <expr>;` 仅在 `loop` 表达式中允许（规则 7.4）".to_string(),
                    );
                }
                v.place.clone()
            }
            // (1) loop {} 内无值 break —— 将 break_type 视为 Unit，与之前的带值 break 比较
            (None, Some(idx)) => {
                let mut type_error: Option<(Type, Type)> = None;
                if let Some(ctx) =
                    self.func_ctx.as_mut().and_then(|fc| fc.loop_exprs.get_mut(idx))
                {
                    match &ctx.break_type {
                        Some(ty) if ty.is_known() && !ty.compatible(&Type::Unit) => {
                            type_error = Some((ty.clone(), Type::Unit));
                        }
                        None => ctx.break_type = Some(Type::Unit),
                        _ => {}
                    }
                }
                if let Some((expected, actual)) = type_error {
                    self.error(format!(
                        "loop 表达式多个 break 类型不一致：{} vs {}（规则 7.4）",
                        expected.display(),
                        actual.display()
                    ));
                }
                PLACEHOLDER.to_string()
            }
            // (2) for/while 内无值 break —— 正常跳出
            (None, None) => PLACEHOLDER.to_string(),
        };

        self.ir.emit("BREAK", arg, PLACEHOLDER, end_label);
    }

    fn gen_continue(&mut self) {
        let in_loop = self
            .func_ctx
            .as_ref()
            .map(|c| c.loop_depth > 0)
            .unwrap_or(false);
        if !in_loop {
            self.error("`continue` 必须位于循环体内（规则 5.4）".to_string());
        }
        let start_label = self
            .func_ctx
            .as_ref()
            .and_then(|c| c.loop_labels.last())
            .map(|l| l.start.clone())
            .unwrap_or_else(|| PLACEHOLDER.to_string());
        self.ir
            .emit("CONTINUE", PLACEHOLDER, PLACEHOLDER, start_label);
    }

    /// 把一个语句块作为子语句处理（push 新作用域）。
    fn gen_block_stmt(&mut self, block: &Block) {
        self.push_scope();
        for s in &block.statements {
            self.gen_stmt(s);
        }
        if let Some(tail) = &block.tail {
            // 作为语句的块：尾表达式只求值，结果丢弃
            self.gen_expr(tail);
        }
        self.check_current_scope_uninferred();
        self.pop_scope();
    }

    fn check_current_scope_uninferred(&mut self) {
        for name in self.table.current_scope_uninferred_names() {
            self.error(format!("变量 `{}` 无法推断类型（规则 2.1）", name));
        }
    }

    /// 数组下标静态越界检查（被 gen_index 与 indexed-assign 共用）。
    /// 仅识别 `Expr::Number` 与 `Expr::Unary{Neg, Number}` 字面量形态；
    /// 解析失败（过大）一律视为越界。
    /// 返回 true 表示静态越界已被检测并报错（供 D-4 调用者决定是否跳过 INDEX 发射）。
    fn check_array_static_oob(&mut self, base: &Expr, index: &Expr, len: usize) -> bool {
        let oob: Option<(bool, String)> = match index {
            Expr::Number { value } => match value.parse::<u128>() {
                Ok(n) => Some((n >= len as u128, value.clone())),
                Err(_) => Some((true, value.clone())),
            },
            Expr::Unary { op: UnaryOp::Neg, expr } => {
                if let Expr::Number { value } = expr.as_ref() {
                    Some((true, format!("-{}", value)))
                } else {
                    None
                }
            }
            // D-6：尝试对常量算术表达式做编译期求值。
            _ => eval_const_i128(index).map(|n| {
                let shown = n.to_string();
                (n < 0 || (n as u128) >= len as u128, shown)
            }),
        };
        if let Some((true, shown)) = oob {
            let name = root_identifier(base)
                .map(|s| format!("数组 `{}` ", s))
                .unwrap_or_default();
            self.error(format!(
                "{}下标 {} 越界，合法范围 [0,{})（规则 8.3）",
                name, shown, len
            ));
            return true;
        }
        false
    }

    fn check_condition_type(&mut self, ty: &Type, ctx: &str) {
        if !ty.is_known() {
            return;
        }
        // D-1：对齐 Rust 严格语义，条件仅接受 bool。
        if !matches!(ty, Type::Bool) {
            self.error(format!(
                "{} 条件表达式类型 {} 不可作为条件（需要 bool）",
                ctx,
                ty.display()
            ));
        }
    }

    // ------------------------------------------------------------------
    // 表达式
    // ------------------------------------------------------------------

    fn gen_expr(&mut self, expr: &Expr) -> ExprValue {
        if !self.depth_enter() {
            self.depth_leave();
            return ExprValue::error();
        }
        let r = self.gen_expr_inner(expr);
        self.depth_leave();
        r
    }

    fn gen_expr_inner(&mut self, expr: &Expr) -> ExprValue {
        match expr {
            Expr::Number { value } => {
                if value.parse::<i32>().is_err() {
                    self.error(format!(
                        "整数字面量 `{}` 超出 i32 范围（规则 0.1）",
                        value
                    ));
                }
                ExprValue::new(Type::I32, value.clone())
            }
            Expr::Identifier { name } => self.gen_identifier(name),
            Expr::Unary { op, expr } => self.gen_unary(*op, expr),
            Expr::Binary { left, op, right } => self.gen_binary(left, *op, right),
            Expr::Call { callee, args } => self.gen_call(callee, args),
            Expr::Index { base, index } => self.gen_index(base, index),
            Expr::Field { base, field } => self.gen_field(base, field),
            Expr::Array { elements } => self.gen_array(elements),
            Expr::Tuple { elements } => self.gen_tuple(elements),
            Expr::Block { block } => self.gen_block_expr(block),
            Expr::If { condition, then_branch, else_branch } => {
                self.gen_if_expr(condition, then_branch, else_branch)
            }
            Expr::Loop { body } => self.gen_loop_expr(body),
        }
    }

    fn gen_identifier(&mut self, name: &str) -> ExprValue {
        let info = self
            .table
            .lookup(name)
            .map(|s| (s.ty.clone(), s.initialized));
        match info {
            None => {
                // 变量查不到时回退到函数表：若是函数名被当作表达式使用，
                // 让后续的 gen_call 等以"类型不匹配"形式报错（PDF 例 program_3_3__4）。
                if self.table.lookup_function(name).is_some() {
                    return ExprValue::new(Type::Function, name.to_string());
                }
                self.error(format!("变量 `{}` 未声明（规则 2.2）", name));
                ExprValue::error()
            }
            Some((ty, initialized)) => {
                if !initialized {
                    self.error(format!(
                        "变量 `{}` 在赋值前被使用（规则 2.2）",
                        name
                    ));
                    // R5-7: 未初始化变量被使用时把 place 置为占位符 `_`，
                    // 避免下游 IR 出现 `= x _ y`（x 未赋值）误导解释器读未定义槽位。
                    // 现 IR 形态变为 `= _ _ y`，解释器忽略占位读取。
                    return ExprValue::new(ty, PLACEHOLDER.to_string());
                }
                ExprValue::new(ty, name.to_string())
            }
        }
    }

    fn gen_unary(&mut self, op: UnaryOp, inner: &Expr) -> ExprValue {
        // R8-1: -2147483648 (i32::MIN) 的正部分 2147483648 超出 i32::MAX，
        // 直接走 gen_expr(Expr::Number) 会被 R4-1 误判溢出。这里在 Neg 分支
        // 拦截 Expr::Number，按合成后的值校验 i32 范围。
        // R9-1: 进一步——若正部分本身已经超 i32::MAX 但合并后仍合法（即
        // i32::MIN 这一独苗），不再发 NEG 四元式，直接以合并后的 "-2147483648"
        // 作为立即数返回，避免下游 IR 解释器把无法 parse::<i32>() 的
        // "2147483648" 当变量名查找失败。
        let folded_min = matches!(
            (op, inner),
            (UnaryOp::Neg, Expr::Number { value })
                if value.parse::<i32>().is_err()
                    && format!("-{}", value).parse::<i32>().is_ok()
        );
        let v = match (op, inner) {
            (UnaryOp::Neg, Expr::Number { value }) => {
                if format!("-{}", value).parse::<i32>().is_err() {
                    self.error(format!(
                        "整数字面量 `-{}` 超出 i32 范围（规则 0.1）",
                        value
                    ));
                    ExprValue::new(Type::I32, value.clone())
                } else if folded_min {
                    ExprValue::new(Type::I32, format!("-{}", value))
                } else {
                    ExprValue::new(Type::I32, value.clone())
                }
            }
            _ => self.gen_expr(inner),
        };
        match op {
            UnaryOp::Neg => {
                if v.ty.is_known() && !v.ty.is_integer() {
                    self.error(format!(
                        "一元 `-` 仅支持 i32，实际类型 {}",
                        v.ty.display()
                    ));
                }
                if folded_min {
                    // 直接返回合并后的立即数 "-2147483648"，跳过 NEG 四元式
                    return ExprValue::new(Type::I32, v.place);
                }
                let t = self.ir.new_temp();
                self.ir.emit("NEG", v.place, PLACEHOLDER, &t);
                ExprValue::new(Type::I32, t)
            }
            UnaryOp::Ref => {
                if let Some(name) = root_identifier(inner) {
                    self.register_borrow(name, false);
                }
                ExprValue::new(
                    Type::Ref { mutable: false, inner: Box::new(v.ty) },
                    format!("&{}", v.place),
                )
            }
            UnaryOp::RefMut => {
                if let Some(name) = root_identifier(inner) {
                    if let Some(sym) = self.table.lookup(name) {
                        if !sym.mutable {
                            self.error(format!(
                                "不能对不可变变量 `{}` 创建可变引用（规则 6.3）",
                                name
                            ));
                        }
                    }
                    self.register_borrow(name, true);
                    ExprValue::new(
                        Type::Ref { mutable: true, inner: Box::new(v.ty) },
                        format!("&mut {}", v.place),
                    )
                } else {
                    // R5-1: `&mut <rvalue>` / `&mut <literal>` / `&mut <call>()` 等
                    // 没有可绑定的左值根。Rust 拒绝；本课程同样视为非法。
                    if v.ty.is_known() {
                        self.error(
                            "`&mut` 只能作用于可变变量、字段或下标（规则 6.3）".to_string(),
                        );
                    }
                    ExprValue::new(Type::Error, format!("&mut {}", v.place))
                }
            }
            UnaryOp::Deref => match v.ty {
                Type::Ref { inner, .. } => {
                    let t = self.ir.new_temp();
                    self.ir.emit("DEREF", v.place, PLACEHOLDER, &t);
                    ExprValue::new(*inner, t)
                }
                Type::Error => ExprValue::error(),
                other => {
                    if other.is_known() {
                        self.error(format!(
                            "无法解引用非引用类型 {}（规则 6.4）",
                            other.display()
                        ));
                    }
                    ExprValue::error()
                }
            },
        }
    }

    fn gen_binary(&mut self, left: &Expr, op: BinaryOp, right: &Expr) -> ExprValue {
        if matches!(op, BinaryOp::Range) {
            let _ = self.gen_expr(left);
            let _ = self.gen_expr(right);
            return ExprValue::new(Type::Range, PLACEHOLDER.to_string());
        }
        let l = self.gen_expr(left);
        let r = self.gen_expr(right);
        let (op_str, is_cmp) = bin_op_info(op);
        // 类型检查：算术与比较都要求 i32
        let both_known = l.ty.is_known() && r.ty.is_known();
        if both_known {
            // BUG B-4：原本会渲染成"实际类型 函数 与 i32"，对用户不直观。
            // 针对函数名作运算数的常见误用专门给出"加 `()` 调用"的提示。
            let l_is_fn = matches!(l.ty, Type::Function);
            let r_is_fn = matches!(r.ty, Type::Function);
            if l_is_fn || r_is_fn {
                let names: Vec<String> = [l_is_fn.then(|| l.place.clone()), r_is_fn.then(|| r.place.clone())]
                    .into_iter()
                    .flatten()
                    .collect();
                self.error(format!(
                    "运算 `{}` 操作数不能是函数名 `{}`（请加 `()` 调用）",
                    op_str,
                    names.join("`、`")
                ));
            } else if !l.ty.is_integer() || !r.ty.is_integer() {
                self.error(format!(
                    "运算 `{}` 仅支持 i32，实际类型 {} 与 {}",
                    op_str,
                    l.ty.display(),
                    r.ty.display()
                ));
            }
        }
        let t = self.ir.new_temp();
        self.ir.emit(op_str, l.place, r.place, &t);
        let result_ty = if is_cmp { Type::Bool } else { Type::I32 };
        ExprValue::new(result_ty, t)
    }

    fn gen_call(&mut self, callee: &Expr, args: &[Expr]) -> ExprValue {
        let name = match callee {
            Expr::Identifier { name } => name.clone(),
            _ => {
                self.error("仅支持具名函数调用".to_string());
                return ExprValue::error();
            }
        };

        let sig = self.table.lookup_function(&name).cloned();
        let Some(sig) = sig else {
            // 区分两种情况：标识符是一个已声明的变量 vs 真的未声明
            if self.table.lookup(&name).is_some() {
                self.error(format!(
                    "变量 `{}` 不是函数，不能被调用（规则 3.5）",
                    name
                ));
            } else {
                self.error(format!("调用未声明的函数 `{}`（规则 3.5）", name));
            }
            for a in args {
                self.gen_expr(a);
            }
            return ExprValue::error();
        };

        // 实参数量检查（规则 3.5）
        if sig.params.len() != args.len() {
            self.error(format!(
                "函数 `{}` 形参数量 {}，实参数量 {} 不一致（规则 3.5）",
                name,
                sig.params.len(),
                args.len()
            ));
        }

        // 求值各实参并发出 PARAM
        let mut arg_places = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            let v = self.gen_expr(a);
            if let Some((pname, pty, _)) = sig.params.get(i) {
                if pty.is_known()
                    && v.ty.is_known()
                    && !pty.compatible(&v.ty)
                {
                    self.error(format!(
                        "函数 `{}` 第 {} 个实参类型 {} 与形参 `{}` 类型 {} 不匹配（规则 3.5）",
                        name,
                        i + 1,
                        v.ty.display(),
                        pname,
                        pty.display()
                    ));
                }
            }
            arg_places.push(v.place);
        }
        for p in &arg_places {
            self.ir
                .emit("PARAM", p.clone(), PLACEHOLDER, PLACEHOLDER);
        }

        if matches!(sig.return_type, Type::Unit) {
            self.ir.emit(
                "CALL",
                name,
                arg_places.len().to_string(),
                PLACEHOLDER,
            );
            ExprValue::new(Type::Unit, PLACEHOLDER.to_string())
        } else {
            let t = self.ir.new_temp();
            self.ir
                .emit("CALL", name, arg_places.len().to_string(), &t);
            ExprValue::new(sig.return_type, t)
        }
    }

    fn gen_index(&mut self, base: &Expr, index: &Expr) -> ExprValue {
        let b = self.gen_expr(base);
        let i = self.gen_expr(index);
        if i.ty.is_known() && !i.ty.is_integer() {
            self.error(format!(
                "数组下标类型 {} 不是整数（规则 8.3）",
                i.ty.display()
            ));
        }
        let (elem_ty, len) = match &b.ty {
            Type::Array { element, length } => ((**element).clone(), Some(*length)),
            Type::Error => return ExprValue::error(),
            other if other.is_known() => {
                self.error(format!(
                    "类型 {} 不可索引（规则 8.3）",
                    other.display()
                ));
                return ExprValue::error();
            }
            _ => (Type::Error, None),
        };
        // 静态越界检查：支持正字面量、负字面量（Unary{Neg, Number}）、
        // 以及超出 u128 的极大正字面量（解析失败一律视为越界）。
        let oob = if let Some(len) = len {
            self.check_array_static_oob(base, index, len)
        } else {
            false
        };
        // D-4：静态越界后不发射 INDEX，避免假设性的"越界访问"留在 IR 中。
        let t = self.ir.new_temp();
        if !oob {
            self.ir.emit("INDEX", b.place, i.place, &t);
        }
        ExprValue::new(elem_ty, t)
    }

    fn gen_field(&mut self, base: &Expr, field: &str) -> ExprValue {
        let b = self.gen_expr(base);
        // 元组字段访问（规则 9.3）
        let idx = match field.parse::<usize>() {
            Ok(i) => i,
            Err(_) => {
                self.error(format!(
                    "元组字段 `{}` 不是合法整数下标（规则 9.3）",
                    field
                ));
                return ExprValue::error();
            }
        };
        let elem_ty = match &b.ty {
            Type::Tuple { elements } => {
                if idx >= elements.len() {
                    self.error(format!(
                        "元组下标 {} 越界，合法范围 [0,{})（规则 9.3）",
                        idx,
                        elements.len()
                    ));
                    Type::Error
                } else {
                    elements[idx].clone()
                }
            }
            Type::Error => return ExprValue::error(),
            other if other.is_known() => {
                self.error(format!(
                    "类型 {} 不支持点字段访问（规则 9.3）",
                    other.display()
                ));
                Type::Error
            }
            _ => Type::Error,
        };
        let t = self.ir.new_temp();
        self.ir.emit("FIELD", b.place, field.to_string(), &t);
        ExprValue::new(elem_ty, t)
    }

    fn gen_array(&mut self, elements: &[Expr]) -> ExprValue {
        let mut elem_ty: Option<Type> = None;
        let mut places = Vec::new();
        for e in elements {
            let v = self.gen_expr(e);
            if let Some(et) = &elem_ty {
                if et.is_known() && v.ty.is_known() && !et.compatible(&v.ty) {
                    self.error(format!(
                        "数组元素类型不一致：{} vs {}（规则 8.2）",
                        et.display(),
                        v.ty.display()
                    ));
                }
            } else if v.ty.is_known() {
                elem_ty = Some(v.ty.clone());
            }
            places.push(v.place);
        }
        // 空数组字面量 `[]` 没有元素可推断类型，用 Error 作元素类型，
        // 经 `compatible` 通配传播，避免对 `let a:[i32;0]=[];` 误报。
        let inferred = Type::Array {
            element: Box::new(elem_ty.unwrap_or(Type::Error)),
            length: elements.len(),
        };
        let t = self.ir.new_temp();
        // D-15：拆为严格四元式形式——先 ARRAY 声明，再逐元素 `[]=`。
        self.ir.emit(
            "ARRAY",
            PLACEHOLDER.to_string(),
            elements.len().to_string(),
            &t,
        );
        for (i, p) in places.into_iter().enumerate() {
            self.ir.emit("[]=", p, i.to_string(), &t);
        }
        ExprValue::new(inferred, t)
    }

    fn gen_tuple(&mut self, elements: &[Expr]) -> ExprValue {
        let mut tys = Vec::new();
        let mut places = Vec::new();
        for e in elements {
            let v = self.gen_expr(e);
            tys.push(v.ty);
            places.push(v.place);
        }
        let ty = if tys.is_empty() {
            Type::Unit
        } else {
            Type::Tuple { elements: tys }
        };
        let t = self.ir.new_temp();
        // D-15：拆为严格四元式形式——先 TUPLE 声明，再逐字段 `.=`。
        self.ir.emit(
            "TUPLE",
            PLACEHOLDER.to_string(),
            elements.len().to_string(),
            &t,
        );
        for (i, p) in places.into_iter().enumerate() {
            self.ir.emit(".=", p, i.to_string(), &t);
        }
        ExprValue::new(ty, t)
    }

    fn gen_block_expr(&mut self, block: &Block) -> ExprValue {
        self.push_scope();
        for s in &block.statements {
            self.gen_stmt(s);
        }
        let result = if let Some(tail) = &block.tail {
            self.gen_expr(tail)
        } else if matches!(
            block.statements.last(),
            Some(Statement::Return { .. } | Statement::Break { .. } | Statement::Continue)
        ) {
            // D-2：块体以发散语句结束（return / break / continue），整体类型为 Never。
            ExprValue::new(Type::Never, PLACEHOLDER.to_string())
        } else {
            ExprValue::new(Type::Unit, PLACEHOLDER.to_string())
        };
        self.check_current_scope_uninferred();
        self.pop_scope();
        result
    }

    fn gen_if_expr(
        &mut self,
        condition: &Expr,
        then_branch: &Block,
        else_branch: &ElseBranch,
    ) -> ExprValue {
        let cond = self.gen_expr(condition);
        self.check_condition_type(&cond.ty, "if");

        // D-9：条件类型不合法时，跳过 IF_FALSE / LABEL 的发射；
        // 仍递归分析两分支以保持错误恢复，但整体 if 置为 Error。
        let cond_ok = matches!(cond.ty, Type::Bool) || !cond.ty.is_known();
        if !cond_ok {
            let _ = self.gen_block_expr(then_branch);
            match else_branch {
                ElseBranch::Block { block } => {
                    let _ = self.gen_block_expr(block);
                }
                ElseBranch::ElseIf { expr } => {
                    let _ = self.gen_expr(expr);
                }
                ElseBranch::None => {}
            }
            return ExprValue::new(Type::Error, PLACEHOLDER.to_string());
        }

        let label_else = self.ir.new_label();
        let label_end = self.ir.new_label();
        let has_else = !matches!(else_branch, ElseBranch::None);
        let jump_target = if has_else { &label_else } else { &label_end };
        self.ir.emit_if_false(&cond.place, jump_target);

        // then 分支
        let then_val = self.gen_block_expr(then_branch);
        // 只有分支真正产生值时才分配临时变量，避免 Unit/Unit 时的悬空 temp。
        let mut result_temp: Option<String> = None;
        let mut result_ty = then_val.ty.clone();
        // 修复 BUG 5：无 else 的 if 表达式没有"条件为假"路径来提供值，整体必须是 ()。
        // 若 then-tail 求出非 Unit 值（且非 Never），报错并强制结果类型为 Unit。
        if !has_else
            && then_val.ty.is_known()
            && !matches!(then_val.ty, Type::Unit | Type::Never)
        {
            self.error(format!(
                "无 `else` 的 `if` 表达式尾值必须为 `()`，实际类型 {}",
                then_val.ty.display()
            ));
            result_ty = Type::Unit;
        } else if !matches!(then_val.ty, Type::Unit | Type::Never) {
            let t = self.ir.new_temp();
            self.ir.emit("=", then_val.place, PLACEHOLDER, &t);
            result_temp = Some(t);
        }
        if has_else {
            self.ir.emit_goto(&label_end);
            self.ir.emit_label(&label_else);
            let else_val = match else_branch {
                ElseBranch::Block { block } => self.gen_block_expr(block),
                ElseBranch::ElseIf { expr } => self.gen_expr(expr),
                ElseBranch::None => unreachable!(),
            };
            if else_val.ty.is_known()
                && result_ty.is_known()
                && !result_ty.compatible(&else_val.ty)
            {
                self.error(format!(
                    "if 表达式分支类型不一致：{} vs {}",
                    result_ty.display(),
                    else_val.ty.display()
                ));
            }
            // D-2：Never 视为单位元——分支推断时取非 Never 的一边。
            if matches!(result_ty, Type::Unit | Type::Never) {
                result_ty = else_val.ty.clone();
            }
            if !matches!(else_val.ty, Type::Unit | Type::Never) {
                let t = result_temp
                    .clone()
                    .unwrap_or_else(|| self.ir.new_temp());
                self.ir.emit("=", else_val.place, PLACEHOLDER, &t);
                result_temp = Some(t);
            }
        }
        self.ir.emit_label(&label_end);
        let place = result_temp.unwrap_or_else(|| PLACEHOLDER.to_string());
        ExprValue::new(result_ty, place)
    }

    fn gen_loop_expr(&mut self, body: &Block) -> ExprValue {
        let label_start = self.ir.new_label();
        let label_end = self.ir.new_label();
        let result_place = self.ir.new_temp();
        self.ir.emit_label(&label_start);
        if let Some(ctx) = self.func_ctx.as_mut() {
            ctx.loop_depth += 1;
            ctx.loop_exprs.push(LoopExprCtx {
                result_place: result_place.clone(),
                break_type: None,
            });
            let idx = ctx.loop_exprs.len() - 1;
            ctx.loop_labels.push(LoopLabels {
                start: label_start.clone(),
                end: label_end.clone(),
                loop_expr_index: Some(idx),
            });
        }
        self.gen_block_stmt(body);
        let break_type = if let Some(ctx) = self.func_ctx.as_mut() {
            ctx.loop_depth -= 1;
            ctx.loop_labels.pop();
            ctx.loop_exprs.pop().and_then(|loop_ctx| loop_ctx.break_type)
        } else {
            None
        };
        // label_end 仅作为 break 的跳转目标存在（loop 语义本身无 fall-through 退出）。
        // 配合 gen_break 把 end 写入 BREAK 四元式第四元，end 通过 BREAK 可达。
        self.ir.emit_goto(&label_start);
        self.ir.emit_label(&label_end);
        // D-2：loop 体内若没有 break-with-value，loop 表达式整体类型为 Never。
        // 这允许 `let x:i32 = loop {};` 在类型推断中通过（与任意类型 unify）。
        ExprValue::new(break_type.unwrap_or(Type::Never), result_place)
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

fn root_identifier(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Identifier { name } => Some(name),
        Expr::Index { base, .. } | Expr::Field { base, .. } => root_identifier(base),
        _ => None,
    }
}

/// D-6：对字面量 / Unary{Neg, ...} / 二元 Add/Sub/Mul/Div 做编译期求值。
/// 任何含变量/调用/索引等 runtime 依赖的表达式都返回 None。
fn eval_const_i128(expr: &Expr) -> Option<i128> {
    match expr {
        Expr::Number { value } => value.parse::<i128>().ok(),
        Expr::Unary { op: UnaryOp::Neg, expr } => eval_const_i128(expr).and_then(|v| 0i128.checked_sub(v)),
        Expr::Binary { left, op, right } => {
            let l = eval_const_i128(left)?;
            let r = eval_const_i128(right)?;
            match op {
                BinaryOp::Add => l.checked_add(r),
                BinaryOp::Sub => l.checked_sub(r),
                BinaryOp::Mul => l.checked_mul(r),
                BinaryOp::Div => {
                    if r == 0 { None } else { l.checked_div(r) }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// 判断表达式是否是"需要回写"的左值链（Index/Field/Deref），
/// 即 `gen_expr` 会发出 INDEX/FIELD/DEREF 把值复制到新临时变量，
/// 直接对该临时写 `[]=`/`.=`/`*=` 不会反映回原变量。
fn is_place_chain(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Index { .. }
            | Expr::Field { .. }
            | Expr::Unary { op: UnaryOp::Deref, .. }
    )
}

/// 将 BinaryOp 转为四元式 op 字符串及 (是否比较)。
fn bin_op_info(op: BinaryOp) -> (&'static str, bool) {
    match op {
        BinaryOp::Add => ("+", false),
        BinaryOp::Sub => ("-", false),
        BinaryOp::Mul => ("*", false),
        BinaryOp::Div => ("/", false),
        BinaryOp::Lt => ("<", true),
        BinaryOp::Le => ("<=", true),
        BinaryOp::Gt => (">", true),
        BinaryOp::Ge => (">=", true),
        BinaryOp::Eq => ("==", true),
        BinaryOp::Ne => ("!=", true),
        BinaryOp::Range => ("..", false),
    }
}

// 保留 TypeNode 引入用作未来扩展（如解析数组长度等）。
#[allow(dead_code)]
fn _force_type_node_use(_n: &TypeNode) {}
