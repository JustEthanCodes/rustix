// External module body for `mod external;` in ring3.rs. The kernel build
// compiler looks this up as crates/rustz/samples/external.rs (module path
// `external` below the samples directory).

pub const OFFSET: i64 = 5;

pub struct Counter {
    pub value: i64,
}

pub static mut CALLS: i64 = 0;

pub fn double(value: i64) -> i64 {
    return value * 2;
}

pub fn bump() -> i64 {
    CALLS = CALLS + 1;
    return CALLS;
}
