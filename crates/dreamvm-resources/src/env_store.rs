//! VM-owned environment-variable table.
//!
//! # What this is
//!
//! A process-global, ordered key/value store that backs `os:getenv/{0,1,2}`,
//! `os:putenv/2`, and `os:unsetenv/1`, and that supplies the base environment
//! for child processes spawned via `open_port({spawn, ...})` /
//! `open_port({spawn_executable, ...})` and `os:cmd/{1,2}`.
//!
//! # Why a VM table and not the C environ
//!
//! OTP keeps its environment in a VM-owned table (`erts_osenv_t`, the global
//! `global_env` guarded by `erts_sys_rwlock_global_osenv`) rather than mutating
//! the C `environ` directly -- the `os:*` BIFs read and write that table, and
//! child spawns merge it in (`erl_osenv.c`, `erl_bif_os.c`).  DREAM mirrors that
//! design for a second, harder reason: `std::env::set_var` / `remove_var` are
//! `unsafe fn` in the Rust 2024 edition because concurrent `setenv`/`getenv`
//! across threads is undefined behaviour, and DREAM runs multiple scheduler
//! threads.  Mutating the global C environ from BIF bodies would be genuinely
//! unsound.  A VM table sidesteps that entirely: it is plain safe Rust behind an
//! `RwLock`, and `dreamvm-bif-erlang` keeps its `#![forbid(unsafe_code)]`.
//!
//! # Layer placement
//!
//! Two crates need this table and they do not depend on each other:
//!
//! - `dreamvm-bif-erlang` (layer 6) owns the `os:*` BIFs that read and write it.
//! - `dreamvm-port` (layer 7) reads it to build a child's base environment when
//!   spawning a port.
//!
//! `dreamvm-resources` (layer 5) is the lowest crate both already depend on, so
//! it is the layer-correct shared home -- the same reasoning that placed
//! [`crate::socket_delivery`] here rather than beside `PortTable`.
//!
//! # Single-tenant / per-VM scope
//!
//! Unlike the per-VM registries threaded through `CURRENT_VM`, this table is a
//! single process-global instance.  DREAM is single-tenant for v0.6 (multi-
//! tenant is explicitly v0.6-OUT, see the trust model); there is exactly one
//! host environment per OS process, and OTP itself keeps exactly one
//! `global_env`.  A process-global table is the faithful analogue.
//!
//! # The `std::env` boundary (documented, additive)
//!
//! After a `putenv`, the change is visible to `os:getenv`, `os:cmd`, and port
//! spawns -- the paths that consult this table.  It is *not* visible to Rust /
//! NIF code that reads `std::env::var` directly, because we deliberately do not
//! (cannot soundly) write the C environ.  This is an additive boundary for
//! single-tenant v0.6: the common BEAM consumers all route through the table,
//! and the inverse (reading a host var set before the VM started) works because
//! the table is seeded from `std::env::vars()` on first access.

use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

/// The process-global env table, seeded lazily from the host environment on
/// first access.
///
/// `BTreeMap` keeps keys in sorted order so `os:env/0` produces a stable,
/// deterministic listing (OTP's `erts_osenv_t` is a red-black tree, also
/// sorted-by-key, so this matches the iteration discipline).
fn table() -> &'static RwLock<BTreeMap<String, String>> {
    static TABLE: OnceLock<RwLock<BTreeMap<String, String>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let seed: BTreeMap<String, String> = std::env::vars().collect();
        RwLock::new(seed)
    })
}

/// Look up `key`, returning its value if present.
///
/// Backs `os:getenv/{1,2}`.
pub fn get(key: &str) -> Option<String> {
    table()
        .read()
        .expect("env table lock poisoned")
        .get(key)
        .cloned()
}

/// Snapshot every `(key, value)` pair in key-sorted order.
///
/// Backs `os:env/0` and the child-spawn base environment.
pub fn snapshot() -> Vec<(String, String)> {
    table()
        .read()
        .expect("env table lock poisoned")
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Insert or overwrite `key` -> `value`.
///
/// Backs `os:putenv/2`.  Argument validation (rejecting a key that contains
/// `=`, rejecting atoms, etc.) is the caller's responsibility and lives in the
/// BIF body next to the OTP citations; this store accepts any owned strings.
pub fn put(key: String, value: String) {
    table()
        .write()
        .expect("env table lock poisoned")
        .insert(key, value);
}

/// Remove `key` from the table.  A no-op if the key is absent (matching OTP's
/// `erts_osenv_unset_native`, which returns success even when nothing was
/// removed).
///
/// Backs `os:unsetenv/1`.
pub fn unset(key: &str) {
    table()
        .write()
        .expect("env table lock poisoned")
        .remove(key);
}

#[cfg(test)]
mod tests {
    use super::*;

    // These tests share the one process-global table, so each uses a unique key
    // prefix to avoid cross-test interference.

    #[test]
    fn put_then_get_round_trips() {
        put("DREAM_ENVSTORE_RT".into(), "value-1".into());
        assert_eq!(get("DREAM_ENVSTORE_RT"), Some("value-1".into()));
    }

    #[test]
    fn put_overwrites_existing() {
        put("DREAM_ENVSTORE_OW".into(), "first".into());
        put("DREAM_ENVSTORE_OW".into(), "second".into());
        assert_eq!(get("DREAM_ENVSTORE_OW"), Some("second".into()));
    }

    #[test]
    fn unset_removes() {
        put("DREAM_ENVSTORE_RM".into(), "gone-soon".into());
        unset("DREAM_ENVSTORE_RM");
        assert_eq!(get("DREAM_ENVSTORE_RM"), None);
    }

    #[test]
    fn unset_absent_is_noop() {
        // Must not panic and must leave the key absent.
        unset("DREAM_ENVSTORE_NEVER_SET");
        assert_eq!(get("DREAM_ENVSTORE_NEVER_SET"), None);
    }

    #[test]
    fn snapshot_includes_put_pair() {
        put("DREAM_ENVSTORE_SNAP".into(), "snap-val".into());
        let snap = snapshot();
        assert!(
            snap.iter()
                .any(|(k, v)| k == "DREAM_ENVSTORE_SNAP" && v == "snap-val"),
            "snapshot must contain the put'd pair"
        );
    }

    #[test]
    fn snapshot_is_key_sorted() {
        put("DREAM_ENVSTORE_SORT_B".into(), "b".into());
        put("DREAM_ENVSTORE_SORT_A".into(), "a".into());
        let snap = snapshot();
        let keys: Vec<&String> = snap.iter().map(|(k, _)| k).collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted, "snapshot must be key-sorted");
    }

    #[test]
    fn seeded_from_host_environ() {
        // The harness always has PATH set; the table must surface it because it
        // seeds from std::env::vars() on first access.
        assert!(
            get("PATH").is_some(),
            "table must be seeded from the host environment"
        );
    }
}
