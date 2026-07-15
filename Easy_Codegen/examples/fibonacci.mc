// 迭代计算斐波那契数列第 10 项（0-indexed：0,1,1,2,3,5,8,13,21,34,55）
fn main() -> i32 {
    let mut a: i32 = 0;
    let mut b: i32 = 1;
    let mut i: i32 = 0;
    while i < 10 {
        let mut tmp = a + b;
        a = b;
        b = tmp;
        i = i + 1;
    }
    return a;
}
