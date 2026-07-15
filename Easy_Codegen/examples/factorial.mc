// 递归计算 5! = 120，main 返回值即目标代码运行后的进程退出码
fn fact(mut n: i32) -> i32 {
    if n <= 1 {
        return 1;
    }
    return n * fact(n - 1);
}

fn main() -> i32 {
    return fact(5);
}
