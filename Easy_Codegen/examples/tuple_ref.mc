// 元组字段读写 + 可变引用解引用写：验证复合类型与引用的目标代码正确性
fn main() -> i32 {
    let mut t: (i32, i32) = (10, 20);
    t.0 = 100;
    let mut a: i32 = 1;
    let mut r = &mut a;
    *r = 42;
    return t.0 + t.1 + a;
}
