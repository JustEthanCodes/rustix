// External module body for `mod helpers;` in on_rustix.rs. Init writes this
// file to /rustz/helpers.rs next to /rustz/input.rs so the Rustix-targeted
// compiler resolves `mod helpers;` relative to the input file's directory.

pub mod nested {
    pub fn offset() -> i64 {
        return 1;
    }
}

pub fn twice(value: i64) -> i64 {
    return value * 2;
}
