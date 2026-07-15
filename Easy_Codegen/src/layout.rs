//! 栈帧布局分析。
//!
//! 目标代码生成需要知道每个四元式操作数（局部变量 / 形参 / 临时变量）
//! 占用多少个 8 字节槽位，才能给每个名字分配确定的 `%rbp` 偏移。
//!
//! 四元式本身是"文本化"的中间表示，不直接携带类型；但满足下列不变式：
//! - 形参类型可从 `PARAM_DECL name type mut` 的 `type` 字段（`Type::display()`
//!   的输出）解析得到，是精确类型信息的来源。
//! - 复合值（数组 / 元组）总是先通过 `ARRAY` / `TUPLE` 四元式在某个临时变量
//!   上构造完成，再通过 `[]=` / `.=` 写入各元素，因此复合值的大小可以在
//!   构造时从各元素的大小反推。
//! - 后续的 `=`（拷贝）、`INDEX`（下标读）、`FIELD`（字段读）沿用/派生已知
//!   大小，因此对四元式序列做一次前向扫描即可确定几乎所有名字的大小。
//!
//! 这是课程设计范围内的简化：不支持通过引用间接得到复合类型大小（即
//! `*r` 解引用复合类型），也不支持函数返回复合类型；这些在报告中作为
//! 已知限制说明。

use std::collections::HashMap;

use easy_analyzer::Quadruple;

pub const SLOT: i64 = 8;

/// 一个"名字"（变量/临时变量）的大小信息。
#[derive(Debug, Clone, PartialEq)]
pub enum SizeInfo {
    /// 标量：i32 / bool / 引用指针 / 单元类型，占 1 个槽位。
    Scalar,
    /// 定长数组，`len` 个 `elem` 元素连续存放。
    Array { elem: Box<SizeInfo>, len: usize },
    /// 元组，各字段依次存放；`fields[i]` 是第 i 个字段的大小信息。
    Tuple { fields: Vec<SizeInfo> },
}

impl SizeInfo {
    pub fn slots(&self) -> usize {
        match self {
            SizeInfo::Scalar => 1,
            SizeInfo::Array { elem, len } => elem.slots() * len,
            SizeInfo::Tuple { fields } => fields.iter().map(|f| f.slots()).sum::<usize>().max(1),
        }
    }

    pub fn bytes(&self) -> i64 {
        self.slots() as i64 * SLOT
    }

    /// 元组第 `idx` 个字段相对于元组基址的字节偏移。
    pub fn tuple_field_offset(&self, idx: usize) -> i64 {
        match self {
            SizeInfo::Tuple { fields } => fields[..idx]
                .iter()
                .map(|f| f.bytes())
                .sum::<i64>(),
            _ => 0,
        }
    }
}

/// 解析 `Type::display()` 产生的类型字符串，返回大小信息。
/// 支持：`i32`、`bool`、`()`、`&T`、`&mut T`、`[T; N]`、`(T1, T2, ...)`。
pub fn parse_type_size(s: &str) -> SizeInfo {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('&') {
        let rest = rest.trim();
        let rest = rest.strip_prefix("mut ").unwrap_or(rest);
        let _ = rest; // 引用本身是指针，占 1 槽；不递归其 pointee 大小。
        return SizeInfo::Scalar;
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        // `T; N]` 已经去掉了首尾方括号，形如 "i32; 3"
        if let Some(pos) = split_top_level(inner, ';') {
            let (elem_str, len_str) = inner.split_at(pos);
            let len_str = len_str[1..].trim();
            let len: usize = len_str.parse().unwrap_or(0);
            return SizeInfo::Array {
                elem: Box::new(parse_type_size(elem_str.trim())),
                len,
            };
        }
        return SizeInfo::Scalar;
    }
    if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        let inner = inner.trim();
        if inner.is_empty() {
            return SizeInfo::Scalar; // 单元类型 ()
        }
        let parts = split_top_level_all(inner, ',');
        let fields: Vec<SizeInfo> = parts
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .map(|p| parse_type_size(&p))
            .collect();
        if fields.is_empty() {
            return SizeInfo::Scalar;
        }
        return SizeInfo::Tuple { fields };
    }
    // i32 / bool / 其他标量
    SizeInfo::Scalar
}

/// 在括号嵌套感知下查找第一个顶层出现的 `sep` 字符位置。
fn split_top_level(s: &str, sep: char) -> Option<usize> {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            c if c == sep && depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// 在括号嵌套感知下按顶层 `sep` 切分整个字符串。
fn split_top_level_all(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            c if c == sep && depth == 0 => {
                parts.push(s[start..i].to_string());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(s[start..].to_string());
    parts
}

/// 单个函数体的栈帧布局。
#[derive(Debug, Default)]
pub struct FrameLayout {
    pub info: HashMap<String, SizeInfo>,
    pub offset: HashMap<String, i64>,
    /// 栈帧总大小（已按 16 字节对齐），为正数，`sub $frame_size, %rsp`。
    pub frame_size: i64,
    /// 形参名按声明顺序排列（用于序言拷贝入参）。
    pub params: Vec<String>,
}

impl FrameLayout {
    pub fn size_of(&self, name: &str) -> SizeInfo {
        self.info.get(name).cloned().unwrap_or(SizeInfo::Scalar)
    }

    pub fn offset_of(&self, name: &str) -> i64 {
        *self.offset.get(name).unwrap_or(&0)
    }
}

/// 对一个函数体（`FUNC` 到 `END_FUNC` 之间，不含首尾）的四元式做布局分析。
pub fn analyze_function(quads: &[Quadruple]) -> FrameLayout {
    let mut info: HashMap<String, SizeInfo> = HashMap::new();
    let mut params: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let mut seen: HashMap<String, bool> = HashMap::new();

    // pending：正在构造中的 ARRAY/TUPLE 临时变量。
    struct PendingArray {
        len: usize,
    }
    struct PendingTuple {
        fields: Vec<Option<SizeInfo>>,
    }
    let mut pending_array: HashMap<String, PendingArray> = HashMap::new();
    let mut pending_tuple: HashMap<String, PendingTuple> = HashMap::new();

    let touch = |name: &str, order: &mut Vec<String>, seen: &mut HashMap<String, bool>| {
        if name == "_" || is_immediate(name) {
            return;
        }
        if !seen.contains_key(name) {
            seen.insert(name.to_string(), true);
            order.push(name.to_string());
        }
    };

    for q in quads {
        // 记录所有出现过的具名操作数，保证槽位分配顺序稳定。
        touch(&q.arg1, &mut order, &mut seen);
        touch(&q.arg2, &mut order, &mut seen);
        touch(&q.result, &mut order, &mut seen);

        match q.op.as_str() {
            "PARAM_DECL" => {
                let name = q.arg1.clone();
                let ty = parse_type_size(&q.arg2);
                info.insert(name.clone(), ty);
                params.push(name);
            }
            "ARRAY" => {
                let len: usize = q.arg2.parse().unwrap_or(0);
                pending_array.insert(q.result.clone(), PendingArray { len });
            }
            "[]=" => {
                // q.arg1 = value, q.arg2 = index, q.result = array
                if let Some(p) = pending_array.remove(&q.result) {
                    let elem = info
                        .get(&q.arg1)
                        .cloned()
                        .unwrap_or(SizeInfo::Scalar);
                    info.insert(
                        q.result.clone(),
                        SizeInfo::Array {
                            elem: Box::new(elem),
                            len: p.len,
                        },
                    );
                }
            }
            "TUPLE" => {
                let count: usize = q.arg2.parse().unwrap_or(0);
                pending_tuple.insert(
                    q.result.clone(),
                    PendingTuple {
                        fields: vec![None; count],
                    },
                );
            }
            ".=" => {
                // q.arg1 = value, q.arg2 = field index, q.result = tuple
                let idx: usize = q.arg2.parse().unwrap_or(0);
                let elem = info.get(&q.arg1).cloned().unwrap_or(SizeInfo::Scalar);
                let mut finished: Option<SizeInfo> = None;
                if let Some(p) = pending_tuple.get_mut(&q.result) {
                    if idx < p.fields.len() {
                        p.fields[idx] = Some(elem);
                    }
                    if p.fields.iter().all(|f| f.is_some()) {
                        let fields = p
                            .fields
                            .iter()
                            .map(|f| f.clone().unwrap_or(SizeInfo::Scalar))
                            .collect();
                        finished = Some(SizeInfo::Tuple { fields });
                    }
                }
                if let Some(ty) = finished {
                    pending_tuple.remove(&q.result);
                    info.insert(q.result.clone(), ty);
                }
            }
            "=" | "*=" => {
                // 拷贝：dst 大小沿用 src（第一次见到的定义）。
                let src_info = info.get(&q.arg1).cloned();
                if let Some(si) = src_info {
                    info.insert(q.result.clone(), si);
                } else {
                    info.entry(q.result.clone()).or_insert(SizeInfo::Scalar);
                }
            }
            "INDEX" => {
                let elem = match info.get(&q.arg1) {
                    Some(SizeInfo::Array { elem, .. }) => (**elem).clone(),
                    _ => SizeInfo::Scalar,
                };
                info.insert(q.result.clone(), elem);
            }
            "FIELD" => {
                let idx: usize = q.arg2.parse().unwrap_or(0);
                let elem = match info.get(&q.arg1) {
                    Some(SizeInfo::Tuple { fields }) => {
                        fields.get(idx).cloned().unwrap_or(SizeInfo::Scalar)
                    }
                    _ => SizeInfo::Scalar,
                };
                info.insert(q.result.clone(), elem);
            }
            _ => {
                // 其余操作码（算术/比较/CALL/NEG/DEREF 等）结果一律为标量。
                if q.result != "_" && !q.result.is_empty() {
                    info.entry(q.result.clone()).or_insert(SizeInfo::Scalar);
                }
            }
        }
    }

    // 为所有出现过的名字分配偏移（形参优先靠前，便于序言写回，其余按出现顺序）。
    let mut offset: HashMap<String, i64> = HashMap::new();
    let mut cursor: i64 = 0;
    let assign = |name: &str, info: &HashMap<String, SizeInfo>, offset: &mut HashMap<String, i64>, cursor: &mut i64| {
        if offset.contains_key(name) {
            return;
        }
        let size = info.get(name).cloned().unwrap_or(SizeInfo::Scalar);
        *cursor += size.bytes();
        offset.insert(name.to_string(), -*cursor);
    };
    for p in &params {
        assign(p, &info, &mut offset, &mut cursor);
    }
    for n in &order {
        assign(n, &info, &mut offset, &mut cursor);
    }

    let frame_size = ((cursor + 15) / 16) * 16;

    FrameLayout {
        info,
        offset,
        frame_size: frame_size.max(16),
        params,
    }
}

/// 判断一个 place 是否是整数字面量（含负号）。
pub fn is_immediate(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}
