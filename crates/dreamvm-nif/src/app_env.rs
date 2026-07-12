//! Typed application-environment accessors: reading `application:get_env`
//! config from Rust (v0.8 C6; the `06-imports.md` boot-validation analogy).
//!
//! The config twin of typed imports ([`super::imports`]). The `#[app_env]` /
//! `#[env]` macros ([`dreamvm_nif_derive`]) turn a body-less accessor signature
//! into a typed, read-through read of one `application:get_env(App, Key)` value,
//! decoded through the codec into the declared Rust type.
//!
//! ## Read-through, not snapshot (OTP-faithful)
//!
//! OTP's `application:get_env/2,3` reads the application controller's live
//! `ac_tab` on every call, so a post-init `application:set_env` is visible to
//! the very next read. This accessor matches that exactly: it calls the host on
//! every read and NEVER caches. Caching a snapshot at first read would make a
//! later `set_env` invisible -- a silent BEAM divergence, the class of bug the
//! whole design forbids. Config reads ARE boot-hot in native init, but the fix
//! for that is a cheap host lookup (an ETS-equivalent `ac_tab` read), not
//! accessor-side caching that breaks the mutation contract.
//!
//! This module is the runtime the generated code lands on:
//!
//! - [`AppEnvRegistration`] -- the compile-time `{app, key, type_name}` record
//!   each accessor emits as a `static` and submits to an [`inventory`] set, so
//!   the whole registered config surface is walkable at boot with no init call.
//! - [`AppEnvHost`] -- the read seam a call CONTEXT implements (the C3 `Node`,
//!   later an in-scheduler `Env` host): it reads `application:get_env(App, Key)`
//!   and hands back the raw value term (or `None` for `undefined`). Kept
//!   `Term`-typed and `#[doc(hidden)]` like [`super::imports::ImportHost`];
//!   authors never name it.
//! - The boot validation contract ([`validate_registered_app_env`]) -- the
//!   `06-imports.md` boot-check shape, over an abstract oracle the caller
//!   supplies so this layer needs no upward dependency. UNLIKE imports, an unset
//!   key is a LEGAL OTP state (`get_env` returns `undefined`), so it WARNS
//!   rather than failing boot.

use crate::__private::Term;
use crate::ConvError;

// ---------------------------------------------------------------------------
// AppEnvError
// ---------------------------------------------------------------------------

/// Why a typed app-env accessor did not produce its value.
#[derive(Debug)]
pub enum AppEnvError {
    /// `application:get_env(App, Key)` returned `undefined`: the key is unset
    /// for the application. A LEGAL OTP state, not an infrastructure failure --
    /// the caller decides whether an unset key is fatal (a Rust `?` propagates
    /// it; `.unwrap_or(default)` supplies a default the `get_env/3` way, so the
    /// macro needs no `default` option of its own).
    Undefined {
        /// The application whose environment was read.
        app: &'static str,
        /// The unset key.
        key: &'static str,
    },
    /// The key is set, but its value did not decode into the requested type --
    /// a config type mismatch (a string where a `u32` was declared).
    Decode(ConvError),
}

impl std::fmt::Display for AppEnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undefined { app, key } => {
                write!(
                    f,
                    "app_env undefined: application `{app}` has no `{key}` set"
                )
            }
            Self::Decode(e) => write!(f, "app_env decode failed: {e}"),
        }
    }
}

impl std::error::Error for AppEnvError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(error) => Some(error),
            Self::Undefined { .. } => None,
        }
    }
}

// ---------------------------------------------------------------------------
// AppEnvRegistration + the inventory set
// ---------------------------------------------------------------------------

/// The compile-time registration of one accessor: `{app, key, type_name}`. The
/// `#[env]` macro emits one as a private static (the accessor references it) and
/// submits a copy to the [`inventory`] set so boot validation + `native_info`
/// introspection walk the whole registered config surface with no init call.
///
/// `app` / `key` are the atoms the BEAM side is addressed by, minted host-side
/// (never from decoded input).
#[derive(Debug, Clone, Copy)]
pub struct AppEnvRegistration {
    /// The application whose environment holds `key` (a lowercase Erlang atom).
    pub app: &'static str,
    /// The environment key (a lowercase Erlang atom).
    pub key: &'static str,
    /// The Rust type the accessor decodes into -- for `native_info` display.
    pub type_name: &'static str,
}

inventory::collect!(AppEnvRegistration);

/// Iterate every registered app-env accessor (`#[app_env]` / `#[env]`), in
/// unspecified order. The walk boot validation and introspection run over.
pub fn registered_app_env() -> impl Iterator<Item = &'static AppEnvRegistration> {
    inventory::iter::<AppEnvRegistration>.into_iter()
}

// ---------------------------------------------------------------------------
// AppEnvHost -- the read seam
// ---------------------------------------------------------------------------

/// The read seam a native call CONTEXT implements so a generated accessor can
/// read one `application:get_env(App, Key)` value.
///
/// Implementor seam, `Term`-typed and `#[doc(hidden)]` like
/// [`super::imports::ImportHost`]: a call context (the off-VM C3 `Node`, later
/// an in-scheduler `Env` host) reads the application controller's live value and
/// hands back the raw term, or `None` for `undefined`. Read-through by contract
/// (see the module docs): every call reads the current value.
#[doc(hidden)]
pub trait AppEnvHost {
    /// Read `application:get_env(app, key)`: the raw value term, or `None` when
    /// the key is unset (`undefined`).
    fn get_env(&self, app: &str, key: &str) -> Option<Term>;
}

/// The generated-code entry the `#[env]` macro emits its read through: read
/// `reg` on `host`, then decode the value as `T`. Keeps the generated body one
/// line and the `Term` seam out of the expansion. Not a stable API.
#[doc(hidden)]
pub fn read_and_decode<T: crate::Decode, H: AppEnvHost>(
    host: &H,
    reg: &AppEnvRegistration,
) -> Result<T, AppEnvError> {
    match host.get_env(reg.app, reg.key) {
        Some(value) => crate::TermRef::new(&value)
            .decode::<T>()
            .map_err(AppEnvError::Decode),
        None => Err(AppEnvError::Undefined {
            app: reg.app,
            key: reg.key,
        }),
    }
}

// ---------------------------------------------------------------------------
// Boot validation (the 06-imports.md shape)
// ---------------------------------------------------------------------------

/// Whether a registered key is currently satisfiable, as reported by the
/// caller's env oracle (the application controller, above this layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEnvKeyStatus {
    /// The application is loaded and the key is set.
    Set,
    /// The application is loaded but the key is unset (`get_env` -> `undefined`).
    /// NOT a boot failure -- a legal OTP state -- but reported so a typo'd key
    /// surfaces at boot, not at a first native read deep in init.
    Unset,
    /// The application is not loaded yet: defer and re-check when it starts.
    AppNotLoaded,
}

/// The outcome of boot-time app-env validation ([`validate_registered_app_env`]).
///
/// UNLIKE [`super::imports::ImportBootReport`], there is no `should_fail_boot`:
/// an unset config key is a legal OTP state (`get_env` returns `undefined`), so
/// this report WARNS. The caller decides whether an unset key its own accessors
/// treat as required is fatal.
#[derive(Debug, Default, Clone)]
pub struct AppEnvBootReport {
    /// Accessors whose application IS loaded but whose key is unset. Warned.
    pub unset: Vec<&'static AppEnvRegistration>,
    /// Accessors whose application is not loaded yet: re-check when it starts.
    pub deferred: Vec<&'static AppEnvRegistration>,
}

/// Validate every registered accessor against `oracle` at boot.
///
/// `oracle(app, key)` reports the key's current status; the caller (which owns
/// the application controller) supplies it so this layer needs no upward
/// dependency -- the same abstract-oracle shape as
/// [`super::imports::validate_registered_imports`], and the same reason (the
/// codec layer must not depend upward on the code/app controller).
pub fn validate_registered_app_env(
    oracle: impl Fn(&str, &str) -> AppEnvKeyStatus,
) -> AppEnvBootReport {
    let mut report = AppEnvBootReport::default();
    for reg in registered_app_env() {
        match oracle(reg.app, reg.key) {
            AppEnvKeyStatus::Set => {}
            AppEnvKeyStatus::Unset => report.unset.push(reg),
            AppEnvKeyStatus::AppNotLoaded => report.deferred.push(reg),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::__private::Term;
    use std::collections::HashMap;

    // A test host standing in for the application controller: a static config
    // map, read-through on every `get_env`.
    struct MapHost(HashMap<(&'static str, &'static str), Term>);

    impl AppEnvHost for MapHost {
        fn get_env(&self, app: &str, key: &str) -> Option<Term> {
            // Owned lookup: the value is cloned out, exactly as a real
            // `ac_tab` read copies the term into the reader's arena.
            self.0
                .iter()
                .find(|((a, k), _)| *a == app && *k == key)
                .map(|(_, v)| v.clone())
        }
    }

    const POOL_SIZE: AppEnvRegistration = AppEnvRegistration {
        app: "skutter",
        key: "pool_size",
        type_name: "u32",
    };
    const ENDPOINT: AppEnvRegistration = AppEnvRegistration {
        app: "skutter",
        key: "endpoint",
        type_name: "String",
    };

    fn host_with(pairs: Vec<((&'static str, &'static str), Term)>) -> MapHost {
        MapHost(pairs.into_iter().collect())
    }

    #[test]
    fn read_through_decodes_a_set_value() {
        let host = host_with(vec![(("skutter", "pool_size"), Term::int(16))]);
        let v: u32 = read_and_decode(&host, &POOL_SIZE).expect("set + decodes");
        assert_eq!(v, 16);
    }

    #[test]
    fn an_unset_key_is_undefined_not_a_crash() {
        let host = host_with(vec![]);
        match read_and_decode::<u32, _>(&host, &POOL_SIZE) {
            Err(AppEnvError::Undefined { app, key }) => {
                assert_eq!(app, "skutter");
                assert_eq!(key, "pool_size");
            }
            other => panic!("an unset key must be Undefined, got {other:?}"),
        }
    }

    #[test]
    fn a_wrong_typed_value_is_a_decode_error() {
        // `pool_size` is set to an atom, but the accessor decodes `u32`.
        let host = host_with(vec![(
            ("skutter", "pool_size"),
            Term::atom(erly_symbols::Atom::known("not_a_number")),
        )]);
        assert!(
            matches!(
                read_and_decode::<u32, _>(&host, &POOL_SIZE),
                Err(AppEnvError::Decode(_))
            ),
            "a value of the wrong type must be a Decode error, not Undefined"
        );
    }

    #[test]
    fn read_is_current_not_a_first_read_snapshot() {
        // The read-through contract: two hosts holding different values for the
        // same key return different reads -- there is no cached snapshot from a
        // prior read (the accessor holds no state, so a real `set_env` between
        // reads would be seen; this asserts the accessor is stateless).
        let a: u32 = read_and_decode(
            &host_with(vec![(("skutter", "pool_size"), Term::int(4))]),
            &POOL_SIZE,
        )
        .unwrap();
        let b: u32 = read_and_decode(
            &host_with(vec![(("skutter", "pool_size"), Term::int(64))]),
            &POOL_SIZE,
        )
        .unwrap();
        assert_eq!(
            (a, b),
            (4, 64),
            "each read reflects its host's current value"
        );
    }

    // The boot-validation classification, over an explicit set (the real
    // `validate_registered_app_env` walks `inventory`, which cannot be populated
    // deterministically in a unit test -- the integration test exercises the
    // inventory walk with a compiled `#[app_env]`).
    fn classify(
        regs: &[&'static AppEnvRegistration],
        oracle: impl Fn(&str, &str) -> AppEnvKeyStatus,
    ) -> AppEnvBootReport {
        let mut report = AppEnvBootReport::default();
        for reg in regs {
            match oracle(reg.app, reg.key) {
                AppEnvKeyStatus::Set => {}
                AppEnvKeyStatus::Unset => report.unset.push(reg),
                AppEnvKeyStatus::AppNotLoaded => report.deferred.push(reg),
            }
        }
        report
    }

    #[test]
    fn boot_warns_an_unset_key_but_does_not_fail() {
        let report = classify(&[&POOL_SIZE, &ENDPOINT], |_, k| {
            if k == "endpoint" {
                AppEnvKeyStatus::Unset
            } else {
                AppEnvKeyStatus::Set
            }
        });
        // No `should_fail_boot`: an unset key is legal, only reported.
        assert_eq!(report.unset.len(), 1);
        assert_eq!(report.unset[0].key, "endpoint");
        assert!(report.deferred.is_empty());
    }

    #[test]
    fn boot_defers_an_unstarted_application() {
        let report = classify(&[&POOL_SIZE], |_, _| AppEnvKeyStatus::AppNotLoaded);
        assert!(report.unset.is_empty());
        assert_eq!(report.deferred.len(), 1);
        assert_eq!(report.deferred[0].app, "skutter");
    }
}
