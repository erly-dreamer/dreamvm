//! Per-VM environment-variable storage.
//!
//! OTP imports the host environment into `erts_osenv_t` when the emulator
//! starts, serves the `os:*` environment BIFs from that table, and merges the
//! table into child-port environments. DREAM follows the same boundary for
//! each VM instance: [`EnvStore::from_host`] samples the host once at VM
//! construction, and all later reads and writes stay in the owned table.
//! DREAM never mutates the process C `environ`. The term model currently holds
//! UTF-8 strings, so host entries whose key or value is not Unicode are skipped
//! rather than making VM boot panic.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::RwLock;

/// Ordered environment variables owned by one VM.
#[derive(Debug)]
pub struct EnvStore {
    values: RwLock<BTreeMap<String, String>>,
}

impl EnvStore {
    /// Sample the host process environment into a fresh VM table.
    #[must_use]
    pub fn from_host() -> Self {
        Self::from_host_pairs(std::env::vars_os())
    }

    fn from_host_pairs(pairs: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        Self::from_pairs(
            pairs.into_iter().filter_map(|(key, value)| {
                Some((key.into_string().ok()?, value.into_string().ok()?))
            }),
        )
    }

    /// Construct a table from explicit pairs.
    ///
    /// This is primarily useful for deterministic composition and tests that
    /// must not mutate the process environment.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            values: RwLock::new(pairs.into_iter().collect()),
        }
    }

    /// Look up `key`, returning its owned value if present.
    pub fn get(&self, key: &str) -> Option<String> {
        self.values
            .read()
            .expect("VM environment lock poisoned")
            .get(key)
            .cloned()
    }

    /// Snapshot every pair in key-sorted order.
    pub fn snapshot(&self) -> Vec<(String, String)> {
        self.values
            .read()
            .expect("VM environment lock poisoned")
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Insert or overwrite `key` with `value`.
    pub fn put(&self, key: String, value: String) {
        self.values
            .write()
            .expect("VM environment lock poisoned")
            .insert(key, value);
    }

    /// Remove `key`. Missing keys are a no-op.
    pub fn unset(&self, key: &str) {
        self.values
            .write()
            .expect("VM environment lock poisoned")
            .remove(key);
    }
}

impl Default for EnvStore {
    fn default() -> Self {
        Self::from_host()
    }
}

#[cfg(test)]
mod tests {
    use super::EnvStore;
    use std::ffi::OsString;

    #[test]
    fn stores_are_independent_and_sorted() {
        let a = EnvStore::from_pairs([
            ("B".to_string(), "a-b".to_string()),
            ("A".to_string(), "a-a".to_string()),
        ]);
        let b = EnvStore::from_pairs([("A".to_string(), "b-a".to_string())]);

        a.put("ONLY_A".to_string(), "yes".to_string());
        b.unset("A");

        assert_eq!(a.get("A").as_deref(), Some("a-a"));
        assert_eq!(a.get("ONLY_A").as_deref(), Some("yes"));
        assert_eq!(b.get("A"), None);
        assert_eq!(
            a.snapshot(),
            vec![
                ("A".to_string(), "a-a".to_string()),
                ("B".to_string(), "a-b".to_string()),
                ("ONLY_A".to_string(), "yes".to_string()),
            ]
        );
    }

    #[test]
    fn fresh_store_samples_host_environment() {
        let store = EnvStore::from_host();
        assert_eq!(store.get("PATH"), std::env::var("PATH").ok());
    }

    #[cfg(unix)]
    #[test]
    fn host_snapshot_skips_non_unicode_pairs() {
        use std::os::unix::ffi::OsStringExt;

        let store = EnvStore::from_host_pairs([
            (OsString::from("VISIBLE"), OsString::from("yes")),
            (
                OsString::from_vec(vec![b'B', 0xff]),
                OsString::from("hidden"),
            ),
            (
                OsString::from("ALSO_HIDDEN"),
                OsString::from_vec(vec![0xff]),
            ),
        ]);

        assert_eq!(store.snapshot(), vec![("VISIBLE".into(), "yes".into())]);
    }
}
