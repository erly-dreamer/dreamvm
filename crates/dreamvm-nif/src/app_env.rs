//! Typed readers for OTP application environment values.
//!
//! `#[app_env]` turns body-less `#[env]` declarations into typed reads of
//! `application:get_env/2`. Each call reads the application controller's live
//! value, so a successful `application:set_env/3,4` is visible immediately.
//! Values are decoded through the ordinary DREAM codec.
//!
//! The generated registration records also let the boot layer report accessors
//! whose application is not loaded or whose key is not set. An unset key is a
//! normal OTP result; the accessor returns [`AppEnvError::Undefined`] and lets
//! the application choose whether to provide a default or stop.
//! Runtime lookup failures remain distinct as [`AppEnvError::Lookup`].

use crate::__private::Term;
use crate::ConvError;
pub use dreamvm_error::AppEnvLookupError;

// ---------------------------------------------------------------------------
// AppEnvError
// ---------------------------------------------------------------------------

/// Why a typed app-env accessor did not produce its value.
#[derive(Debug)]
pub enum AppEnvError {
    /// `application:get_env(App, Key)` returned `undefined`.
    Undefined {
        /// The application whose environment was read.
        app: &'static str,
        /// The unset key.
        key: &'static str,
    },
    /// The key is set, but its value does not match the declared Rust type.
    Decode {
        /// The application whose environment was read.
        app: &'static str,
        /// The key whose value could not be decoded.
        key: &'static str,
        /// The codec failure, including its nested value path.
        source: ConvError,
    },
    /// The VM could not read the live application environment.
    Lookup {
        /// The application whose environment was read.
        app: &'static str,
        /// The key whose lookup failed.
        key: &'static str,
        /// The runtime lookup failure. Its source chain retains the concrete
        /// cause without exposing interpreter types in this API.
        source: AppEnvLookupError,
    },
}

impl std::fmt::Display for AppEnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undefined { app, key } => {
                write!(f, "application environment value `{app}.{key}` is not set")
            }
            Self::Decode { app, key, source } => write!(
                f,
                "application environment value `{app}.{key}` could not be decoded: {source}"
            ),
            Self::Lookup { app, key, source } => write!(
                f,
                "application environment value `{app}.{key}` could not be read: {source}"
            ),
        }
    }
}

impl std::error::Error for AppEnvError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode { source, .. } => Some(source),
            Self::Lookup { source, .. } => Some(source),
            Self::Undefined { .. } => None,
        }
    }
}

// ---------------------------------------------------------------------------
// AppEnvRegistration + the inventory set
// ---------------------------------------------------------------------------

/// The compile-time registration of one application environment accessor.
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

/// Iterate over registered application environment accessors in unspecified
/// order.
pub fn registered_app_env() -> impl Iterator<Item = &'static AppEnvRegistration> {
    inventory::iter::<AppEnvRegistration>.into_iter()
}

// ---------------------------------------------------------------------------
// AppEnvHost -- the read seam
// ---------------------------------------------------------------------------

/// Runtime seam used by the component-level macro expansion.
#[doc(hidden)]
pub trait AppEnvHost {
    /// Read `application:get_env(app, key)`.
    ///
    /// `Ok(Some(term))` carries the raw value, `Ok(None)` means the key is
    /// unset (`undefined`), and `Err` preserves a runtime lookup failure.
    fn get_env(&self, app: &str, key: &str) -> Result<Option<Term>, AppEnvLookupError>;
}

/// The generated-code entry the `#[env]` macro emits its read through: read
/// `reg` on `host`, then decode the value as `T`. Keeps the generated body one
/// line and the `Term` seam out of the expansion. Not a stable API.
#[doc(hidden)]
pub fn read_and_decode<T: crate::Decode, H: AppEnvHost>(
    host: &H,
    reg: &AppEnvRegistration,
) -> Result<T, AppEnvError> {
    decode_lookup_result(host.get_env(reg.app, reg.key), reg)
}

/// Decode one runtime lookup result for a generated accessor.
#[doc(hidden)]
pub fn decode_lookup_result<T: crate::Decode>(
    lookup: Result<Option<Term>, AppEnvLookupError>,
    reg: &AppEnvRegistration,
) -> Result<T, AppEnvError> {
    match lookup.map_err(|source| AppEnvError::Lookup {
        app: reg.app,
        key: reg.key,
        source,
    })? {
        Some(value) => {
            crate::TermRef::new(&value)
                .decode::<T>()
                .map_err(|source| AppEnvError::Decode {
                    app: reg.app,
                    key: reg.key,
                    source,
                })
        }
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
        fn get_env(&self, app: &str, key: &str) -> Result<Option<Term>, AppEnvLookupError> {
            // Owned lookup: the value is cloned out, exactly as a real
            // `ac_tab` read copies the term into the reader's arena.
            Ok(self
                .0
                .iter()
                .find(|((a, k), _)| *a == app && *k == key)
                .map(|(_, v)| v.clone()))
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
                Err(AppEnvError::Decode { .. })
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
