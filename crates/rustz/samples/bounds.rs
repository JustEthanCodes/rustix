// Rustz sample: intentionally performs a dynamically indexed out-of-bounds
// array access. rustz inserts a runtime bounds check before every indexed
// read or write; the expected behavior is a #UD trap that terminates the
// process with status 134 (128 + 6), which init observes through wait.
// The success-path marker must never print.

fn main() -> i64 {
    let values = [10, 20, 30];
    // The ABI version syscall returns 0x0001_000c (65548), which is far past
    // the array length and is not a compile-time constant to the checker.
    let index: usize = __syscall6(0, 0, 0, 0, 0, 0, 0) as usize;
    let loaded = values[index];
    print("rustz: bounds sample did not trap\n");
    return loaded;
}
