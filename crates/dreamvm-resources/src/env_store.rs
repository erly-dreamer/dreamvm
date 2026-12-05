//! Per-VM environment-variable storage.
//!
//! OTP imports the host environment into `erts_osenv_t` when the emulator
//! starts, serves the `os:*` environment BIFs from that table, and merges the
//! table into child-port environments. DREAM follows the same boundary for
//! each VM instance: [`EnvStore::from_host`] samples the host once at VM
//! construction, and all later reads and writes stay in the owned table.
//! DREAM never mutates the process C `environ`. The table stores native
//! [`OsString`] values so a Unix host snapshot and child environment keep bytes
//! that are not valid UTF-8. The `os:*` BIF boundary is responsible for
//! converting between native strings and BEAM charlists.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::sync::RwLock;

/// Ordered environment variables owned by one VM.
pub struct EnvStore {
    values: RwLock<BTreeMap<OsString, OsString>>,
}

impl core::fmt::Debug for EnvStore {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let len = self
            .values
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("EnvStore")
            .field("len", &len)
            .field("values", &"<redacted>")
            .finish()
    }
}

impl EnvStore {
    /// Sample the host process environment into a fresh VM table.
    #[must_use]
    pub fn from_host() -> Self {
        Self::from_pairs(std::env::vars_os())
    }

    /// Construct a table from explicit pairs.
    ///
    /// This is primarily useful for deterministic composition and tests that
    /// must not mutate the process environment.
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        Self {
            values: RwLock::new(
                pairs
                    .into_iter()
                    .map(|(key, value)| (key.into(), value.into()))
                    .collect(),
            ),
        }
    }

    /// Look up `key`, returning its owned value if present.
    pub fn get(&self, key: impl AsRef<OsStr>) -> Option<OsString> {
        self.values
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key.as_ref())
            .cloned()
    }

    /// Snapshot every pair in key-sorted order.
    pub fn snapshot(&self) -> Vec<(OsString, OsString)> {
        self.values
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Insert or overwrite `key` with `value`.
    ///
    /// This low-level setter performs no OS environment validation (empty
    /// keys, `'='`, or NUL bytes). Callers that take user input validate it
    /// before building a store (see the SDK environment builder), and the
    /// port launcher passes a snapshot to the child environment as recorded.
    pub fn put(&self, key: impl Into<OsString>, value: impl Into<OsString>) {
        self.values
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.into(), value.into());
    }

    /// Remove `key`. Missing keys are a no-op.
    pub fn unset(&self, key: impl AsRef<OsStr>) {
        self.values
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key.as_ref());
    }
}

/// Run `f` against the environment table of the VM installed on this thread.
///
/// A thread with no installed VM, such as a direct standalone BIF test, reads
/// a process-wide table sampled from the host once; no running VM uses it.
pub fn with_current<R>(f: impl FnOnce(&EnvStore) -> R) -> R {
    match crate::vm_settings::current_context() {
        Some(context) => f(context.env()),
        None => {
            static STANDALONE: std::sync::OnceLock<EnvStore> = std::sync::OnceLock::new();
            f(STANDALONE.get_or_init(EnvStore::from_host))
        }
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

        a.put("ONLY_A", "yes");
        b.unset("A");

        assert_eq!(a.get("A").as_deref(), Some(std::ffi::OsStr::new("a-a")));
        assert_eq!(
            a.get("ONLY_A").as_deref(),
            Some(std::ffi::OsStr::new("yes"))
        );
        assert_eq!(b.get("A"), None);
        assert_eq!(
            a.snapshot(),
            vec![
                ("A".into(), "a-a".into()),
                ("B".into(), "a-b".into()),
                ("ONLY_A".into(), "yes".into()),
            ]
        );
    }

    #[test]
    fn fresh_store_samples_host_environment() {
        let store = EnvStore::from_host();
        // Compare the whole snapshot so the test holds on any host, with or
        // without any particular variable (for example `env -u PATH`).
        let mut host: Vec<_> = std::env::vars_os().collect();
        host.sort_unstable();
        assert_eq!(
            store.snapshot(),
            host,
            "the sampled store must hold exactly the host environment"
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_pairs_preserve_non_unicode_bytes() {
        use std::os::unix::ffi::OsStringExt;

        let store = EnvStore::from_pairs([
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

        assert_eq!(
            store.snapshot(),
            vec![
                (
                    OsString::from("ALSO_HIDDEN"),
                    OsString::from_vec(vec![0xff])
                ),
                (
                    OsString::from_vec(vec![b'B', 0xff]),
                    OsString::from("hidden")
                ),
                (OsString::from("VISIBLE"), OsString::from("yes")),
            ]
        );
    }

    // -- RwLock poisoning ---------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_value_lock_does_not_disable_the_store() {
        let store = std::sync::Arc::new(EnvStore::from_pairs([("A", "before")]));

        let owner = std::sync::Arc::clone(&store);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.values.write().expect("write lock");
                panic!("poison the env lock");
            })
            .join()
            .is_err()
        );

        assert_eq!(
            store.get("A").as_deref(),
            Some(std::ffi::OsStr::new("before"))
        );
        store.put("A", "after");
        assert_eq!(
            store.get("A").as_deref(),
            Some(std::ffi::OsStr::new("after"))
        );
        assert_eq!(store.snapshot().len(), 1);
        store.unset("A");
        assert_eq!(store.get("A"), None);
    }

    #[test]
    fn debug_redacts_keys_and_values_including_when_poisoned() {
        let store = std::sync::Arc::new(EnvStore::from_pairs([
            ("SECRET_API_KEY", "super-secret-token-value"),
            ("DATABASE_PASSWORD", "hunter2-password"),
        ]));

        let rendered = format!("{store:?}");
        assert!(rendered.contains("EnvStore"), "got: {rendered}");
        assert!(rendered.contains("len: 2"), "got: {rendered}");
        assert!(rendered.contains("<redacted>"), "got: {rendered}");
        assert!(
            !rendered.contains("SECRET_API_KEY"),
            "leaked key: {rendered}"
        );
        assert!(
            !rendered.contains("super-secret-token-value"),
            "leaked value: {rendered}"
        );
        assert!(
            !rendered.contains("DATABASE_PASSWORD"),
            "leaked key: {rendered}"
        );
        assert!(
            !rendered.contains("hunter2-password"),
            "leaked value: {rendered}"
        );

        let owner = std::sync::Arc::clone(&store);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.values.write().expect("write lock");
                panic!("poison env store lock before debug");
            })
            .join()
            .is_err()
        );

        let poisoned_rendered = format!("{store:?}");
        assert!(poisoned_rendered.contains("len: 2"));
        assert!(poisoned_rendered.contains("<redacted>"));
        assert!(!poisoned_rendered.contains("super-secret-token-value"));
    }
}
