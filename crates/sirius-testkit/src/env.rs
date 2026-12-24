//! Environment variables. The tests of a binary share one environment and run in parallel, so
//! every test gets names of its own.

use std::ffi::OsStr;

/// A variable that no other test knows. It is removed with this value.
pub struct TempEnv(String);

impl TempEnv {
    /// Sets a new variable whose name starts with `prefix`.
    pub fn new(prefix: &str, value: impl AsRef<OsStr>) -> Self {
        let variable = Self(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        variable.set(value);
        variable
    }
    pub fn name(&self) -> &str {
        &self.0
    }
    pub fn set(&self, value: impl AsRef<OsStr>) {
        std::env::set_var(&self.0, value);
    }
    /// Leaves the variable set until the process ends and answers its name, for settings that
    /// outlive the function that builds them.
    pub fn keep(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            std::env::remove_var(&self.0);
        }
    }
}

/// The names of two variables with the key and the IV of the synthetic Master files.
pub fn master_key_env() -> (String, String) {
    let hex = |bytes: std::ops::Range<u8>| bytes.map(|i| format!("{i:02x}")).collect::<String>();
    (
        TempEnv::new("SIRIUS_GLOBAL_MASTER_KEY", hex(0..32)).keep(),
        TempEnv::new("SIRIUS_GLOBAL_MASTER_IV", hex(32..64)).keep(),
    )
}

#[test]
fn a_temporary_variable_has_its_own_name_and_ends_with_its_value() {
    let first = TempEnv::new("SIRIUS_TESTKIT", "one");
    let second = TempEnv::new("SIRIUS_TESTKIT", "two");
    assert_eq!(std::env::var(first.name()).unwrap(), "one");
    second.set("three");
    assert_eq!(std::env::var(second.name()).unwrap(), "three");
    let (removed, kept) = (first.name().to_owned(), second.keep());
    assert_ne!(removed, kept);
    drop(first);
    assert!(std::env::var_os(removed).is_none());
    assert_eq!(std::env::var(&kept).unwrap(), "three");
    std::env::remove_var(kept);
}
