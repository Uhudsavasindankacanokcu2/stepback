pub mod cow;
pub mod engine;
pub mod fork;
pub mod hook;
pub mod json;
pub mod mcp;
pub mod selftest;
pub mod sqlite_inspect;

#[cfg(test)]
mod tests {
    #[test]
    fn selftest_suite_passes() {
        let count = crate::selftest::run_selftest().expect("stepback selftest");
        assert!(count >= 16);
    }
}
