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
//!
//! Names compare as the host does: bytewise on Unix, and on Windows per UTF-16
//! code unit without regard to case, with the shorter name ordered first when
//! one is a prefix of the other (`erts_osenv_t` compares with `_wcsnicmp` and
//! breaks ties by length). Each code unit folds on its own, so `Straße` and
//! `STRASSE` stay distinct and an unpaired surrogate keeps its identity. A
//! Windows table keeps the spelling most recently assigned to a name.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::sync::RwLock;

/// One variable, remembered under its comparison identity.
struct Entry {
    key: OsString,
    value: OsString,
}

/// Ordered environment variables owned by one VM.
pub struct EnvStore {
    /// Whether names that differ only in case denote one variable.
    case_insensitive: bool,
    /// Entries ordered by [`Self::identity`] of their names.
    values: RwLock<BTreeMap<Vec<u8>, Entry>>,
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
        Self::with_name_policy(cfg!(windows), pairs)
    }

    fn with_name_policy<I, K, V>(case_insensitive: bool, pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        let store = Self {
            case_insensitive,
            values: RwLock::default(),
        };
        for (key, value) in pairs {
            store.put(key, value);
        }
        store
    }

    /// The key under which `name` is ordered and compared.
    ///
    /// A case-sensitive name is its native bytes. A case-insensitive name is
    /// its folded UTF-16 code units, each big-endian so that bytewise order is
    /// code-unit order and a proper prefix sorts first.
    fn identity(&self, name: &OsStr) -> Vec<u8> {
        if !self.case_insensitive {
            return name.as_encoded_bytes().to_vec();
        }
        fold_code_units(wide_units(name))
    }

    /// Look up `key`, returning its owned value if present.
    pub fn get(&self, key: impl AsRef<OsStr>) -> Option<OsString> {
        self.values
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&self.identity(key.as_ref()))
            .map(|entry| entry.value.clone())
    }

    /// Snapshot every pair in key-sorted order.
    pub fn snapshot(&self) -> Vec<(OsString, OsString)> {
        self.values
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|entry| (entry.key.clone(), entry.value.clone()))
            .collect()
    }

    /// Insert or overwrite `key` with `value`.
    ///
    /// This low-level setter performs no OS environment validation (empty
    /// keys, `'='`, or NUL bytes). Callers that take user input validate it
    /// before building a store (see the SDK environment builder), and the
    /// port launcher passes a snapshot to the child environment as recorded.
    pub fn put(&self, key: impl Into<OsString>, value: impl Into<OsString>) {
        let key = key.into();
        let identity = self.identity(&key);
        self.values
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                identity,
                Entry {
                    key,
                    value: value.into(),
                },
            );
    }

    /// Remove `key`. Missing keys are a no-op.
    pub fn unset(&self, key: impl AsRef<OsStr>) {
        self.values
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.identity(key.as_ref()));
    }
}

/// The UTF-16 code units of a native name, unpaired surrogates included.
#[cfg(windows)]
fn wide_units(name: &OsStr) -> impl Iterator<Item = u16> + '_ {
    use std::os::windows::ffi::OsStrExt;
    name.encode_wide()
}

/// The UTF-16 code units of a name on a host whose names are not UTF-16.
///
/// Only a test table selects case-insensitive names off Windows, so a name
/// that is not valid Unicode is compared through its lossy form.
#[cfg(not(windows))]
fn wide_units(name: &OsStr) -> impl Iterator<Item = u16> {
    name.to_string_lossy()
        .encode_utf16()
        .collect::<Vec<_>>()
        .into_iter()
}

/// Fold each code unit on its own, as `_wcsnicmp` does, and serialize the
/// result big-endian.
fn fold_code_units(units: impl Iterator<Item = u16>) -> Vec<u8> {
    units
        .flat_map(|unit| fold_code_unit(unit).to_be_bytes())
        .collect()
}

/// A code unit's fold in the `C` locale `_wcsnicmp` runs under at startup:
/// ASCII `A..=Z` lower-cases and every other unit, including `Ä` and
/// unpaired surrogates, is its own fold.
fn fold_code_unit(unit: u16) -> u16 {
    match unit {
        0x41..=0x5a => unit + 0x20,
        _ => unit,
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

    #[test]
    fn case_insensitive_names_share_one_variable_keeping_the_last_spelling() {
        let store = EnvStore::with_name_policy(
            true,
            [("Path", "first"), ("PATH", "second"), ("Other", "x")],
        );

        assert_eq!(
            store.get("path").as_deref(),
            Some(std::ffi::OsStr::new("second"))
        );
        assert_eq!(
            store.snapshot(),
            vec![
                ("Other".into(), "x".into()),
                ("PATH".into(), "second".into()),
            ]
        );

        store.unset("pAtH");
        assert_eq!(store.get("PATH"), None);
        assert_eq!(store.snapshot().len(), 1);
    }

    #[test]
    fn case_folding_is_per_code_unit_not_per_string() {
        // Full-string uppercasing would merge these (`ß` -> `SS`).
        let store =
            EnvStore::with_name_policy(true, [("Stra\u{00DF}e", "sharp"), ("STRASSE", "ss")]);

        assert_eq!(
            store.get("STRA\u{00DF}E").as_deref(),
            Some(std::ffi::OsStr::new("sharp"))
        );
        assert_eq!(
            store.get("strasse").as_deref(),
            Some(std::ffi::OsStr::new("ss"))
        );
        assert_eq!(store.snapshot().len(), 2);
    }

    #[test]
    fn folded_identity_orders_by_code_unit_then_length() {
        let fold = |units: &[u16]| super::fold_code_units(units.iter().copied());

        assert_eq!(fold(&[0x41, 0x62]), fold(&[0x61, 0x42]), "ASCII aliases");
        assert_ne!(fold(&[0x41]), fold(&[0x41, 0x41]), "length breaks a tie");
        assert!(fold(&[0x41]) < fold(&[0x41, 0x41]), "a prefix sorts first");
        assert!(
            fold(&[0x41, 0x7a]) < fold(&[0x42]),
            "code unit before length"
        );
    }

    #[test]
    fn only_ascii_letters_fold() {
        let fold = |units: &[u16]| super::fold_code_units(units.iter().copied());

        assert_ne!(fold(&[0xc4]), fold(&[0xe4]), "Ä and ä stay distinct");
        assert_ne!(
            fold(&"Straße".encode_utf16().collect::<Vec<_>>()),
            fold(&"STRASSE".encode_utf16().collect::<Vec<_>>())
        );
        assert_ne!(fold(&[0x130]), fold(&[0x69]), "İ is not folded");
    }

    #[test]
    fn unpaired_surrogates_keep_their_identity() {
        let fold = |units: &[u16]| super::fold_code_units(units.iter().copied());

        assert_eq!(fold(&[0xd800, 0x61]), fold(&[0xd800, 0x41]));
        assert_ne!(fold(&[0xd800]), fold(&[0xd801]));
        assert_ne!(fold(&[0xd800]), fold(&[0xfffd]), "not replaced with U+FFFD");
        assert_ne!(fold(&[0xdc00]), fold(&[0xd800]));
    }

    #[cfg(windows)]
    #[test]
    fn windows_names_with_unpaired_surrogates_stay_distinct() {
        use std::os::windows::ffi::OsStringExt;

        let lone_high = OsString::from_wide(&[0x56, 0xd800]);
        let lone_low = OsString::from_wide(&[0x56, 0xdc00]);
        let store = EnvStore::from_pairs([(lone_high.clone(), "high"), (lone_low.clone(), "low")]);

        assert_eq!(
            store.get(&lone_high).as_deref(),
            Some(std::ffi::OsStr::new("high"))
        );
        assert_eq!(
            store.get(&lone_low).as_deref(),
            Some(std::ffi::OsStr::new("low"))
        );
        assert_eq!(store.snapshot().len(), 2);
    }

    #[test]
    fn case_sensitive_names_stay_distinct() {
        let store = EnvStore::with_name_policy(false, [("Path", "a"), ("PATH", "b")]);

        assert_eq!(
            store.get("Path").as_deref(),
            Some(std::ffi::OsStr::new("a"))
        );
        assert_eq!(
            store.get("PATH").as_deref(),
            Some(std::ffi::OsStr::new("b"))
        );
        assert_eq!(store.get("path"), None);
        assert_eq!(store.snapshot().len(), 2);
    }

    #[test]
    fn host_policy_follows_the_platform() {
        let store = EnvStore::from_pairs([("Mixed_Case", "v")]);
        assert_eq!(store.get("MIXED_CASE").is_some(), cfg!(windows));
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
