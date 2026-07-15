// 数组字面量 + for-in 遍历求和：10+20+30+40 = 100
fn main() -> i32 {
    let mut a = [10, 20, 30, 40];
    let mut sum: i32 = 0;
    for mut x in a {
        sum = sum + x;
    }
    return sum;
}
