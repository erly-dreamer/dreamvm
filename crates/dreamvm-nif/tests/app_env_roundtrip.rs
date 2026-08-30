//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! v0.8 C6: the `#[app_env]` accessor end to end. The macro generates a typed,
//! read-through accessor over a real `AppEnvHost`, submits its registration to
//! the inventory, and the boot validator walks that inventory -- the config
//! twin of the `#[beam_module]` / `#[import]` proof.

use std::collections::HashMap;

use dreamvm_nif::__private::Term;
use dreamvm_nif::app_env::{
    AppEnvError, AppEnvHost, AppEnvKeyStatus, AppEnvLookupError, registered_app_env,
    validate_registered_app_env,
};
use dreamvm_nif::{ByteList, Encode, TermBuilder};

// The author-facing surface: an application's config, one typed accessor per
// key. `#[env]` uses the function name as the key; `#[env("db_url")]` overrides.
#[dreamvm_nif::app_env("skutter")]
mod config {
    #[env]
    pub(super) fn pool_size() -> u32;

    #[env("db_url")]
    pub(super) fn database() -> String;

    #[env]
    pub(super) fn byte_values() -> ByteList;
}

#[allow(non_snake_case)]
#[dreamvm_nif::app_env("wire_names")]
mod canonical_config {
    #[env]
    pub(super) fn TCPPort() -> u16;

    #[env]
    pub(super) fn version2ID() -> u32;

    #[env]
    pub(super) fn r#type() -> String;

    #[env]
    pub(super) fn already_snake() -> bool;

    #[env("explicit_key2")]
    pub(super) fn ExplicitName() -> i64;
}

// A test host standing in for the application controller: a static config map,
// read-through on every `get_env`.
struct MapHost(HashMap<(String, String), Term>);

impl AppEnvHost for MapHost {
    fn get_env(&self, app: &str, key: &str) -> Result<Option<Term>, AppEnvLookupError> {
        Ok(self.0.get(&(app.to_owned(), key.to_owned())).cloned())
    }
}

fn enc(v: &impl Encode) -> Term {
    let mut b = TermBuilder::new();
    v.encode(&mut b);
    b.finish()
}

fn host(pairs: Vec<((&str, &str), Term)>) -> MapHost {
    MapHost(
        pairs
            .into_iter()
            .map(|((a, k), v)| ((a.to_owned(), k.to_owned()), v))
            .collect(),
    )
}

#[test]
fn accessor_reads_through_and_decodes_typed() {
    let h = host(vec![
        (("skutter", "pool_size"), enc(&16u32)),
        (("skutter", "db_url"), enc(&"postgres://db".to_owned())),
        (
            ("skutter", "byte_values"),
            enc(&ByteList::from(vec![1, 2, 3])),
        ),
    ]);
    assert_eq!(config::pool_size(&h).unwrap(), 16u32);
    assert_eq!(config::database(&h).unwrap(), "postgres://db");
    assert_eq!(
        config::byte_values(&h).unwrap(),
        ByteList::from(vec![1, 2, 3])
    );
}

#[test]
fn inferred_app_env_keys_use_canonical_wire_names() {
    let h = host(vec![
        (("wire_names", "tcp_port"), enc(&4369_u16)),
        (("wire_names", "version2_id"), enc(&2_u32)),
        (("wire_names", "type"), enc(&"worker".to_owned())),
        (("wire_names", "already_snake"), enc(&true)),
        (("wire_names", "explicit_key2"), enc(&-1_i64)),
    ]);
    assert_eq!(canonical_config::TCPPort(&h).unwrap(), 4369);
    assert_eq!(canonical_config::version2ID(&h).unwrap(), 2);
    assert_eq!(canonical_config::r#type(&h).unwrap(), "worker");
    assert!(canonical_config::already_snake(&h).unwrap());
    assert_eq!(canonical_config::ExplicitName(&h).unwrap(), -1);

    let mut keys: Vec<_> = registered_app_env()
        .filter(|registration| registration.app == "wire_names")
        .map(|registration| registration.key)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "already_snake",
            "explicit_key2",
            "tcp_port",
            "type",
            "version2_id",
        ]
    );
}

#[test]
fn an_unset_key_is_undefined_not_a_crash() {
    let h = host(vec![]);
    assert!(
        matches!(
            config::pool_size(&h),
            Err(AppEnvError::Undefined { app, key }) if app == "skutter" && key == "pool_size"
        ),
        "an unset key reads as Undefined, naming the app + key"
    );
}

#[test]
fn a_wrong_typed_value_is_a_decode_error() {
    // `pool_size` is declared `u32` but the stored value is a string.
    let h = host(vec![(("skutter", "pool_size"), enc(&"sixteen".to_owned()))]);
    assert!(matches!(
        config::pool_size(&h),
        Err(AppEnvError::Decode { app, key, .. })
            if app == "skutter" && key == "pool_size"
    ));
}

#[test]
fn a_host_lookup_failure_is_not_undefined() {
    struct FailingHost;

    impl AppEnvHost for FailingHost {
        fn get_env(&self, _app: &str, _key: &str) -> Result<Option<Term>, AppEnvLookupError> {
            Err(AppEnvLookupError::new(std::io::Error::other(
                "application environment unavailable",
            )))
        }
    }

    assert!(matches!(
        config::pool_size(&FailingHost),
        Err(AppEnvError::Lookup { app, key, .. })
            if app == "skutter" && key == "pool_size"
    ));
}

#[test]
fn the_macro_submits_registrations_to_the_inventory() {
    let regs: Vec<_> = registered_app_env()
        .filter(|r| r.app == "skutter")
        .collect();
    // Both accessors registered; the `#[env]` default keys off the function
    // name, the explicit `#[env("db_url")]` overrides it.
    assert!(
        regs.iter()
            .any(|r| r.key == "pool_size" && r.type_name == "u32"),
        "the `#[env]` accessor registers under its function name"
    );
    assert!(
        regs.iter()
            .any(|r| r.key == "db_url" && r.type_name == "String"),
        "the explicit `#[env(\"db_url\")]` key is registered"
    );
    assert!(
        !regs.iter().any(|r| r.key == "database"),
        "the explicit key REPLACES the function name -- `database` is not a key"
    );
}

#[test]
fn boot_validation_walks_the_real_inventory() {
    // The oracle knows only `pool_size` is set; `db_url` is unset.
    let report = validate_registered_app_env(|app, key| match (app, key) {
        ("skutter", "pool_size") => AppEnvKeyStatus::Set,
        ("skutter", _) => AppEnvKeyStatus::Unset,
        // No other app's accessors exist in this test binary's inventory.
        _ => AppEnvKeyStatus::Set,
    });
    // An unset key WARNS (is reported), it does not fail boot: there is no
    // `should_fail_boot` on the app-env report, because `undefined` is legal.
    assert!(
        report.unset.iter().any(|r| r.key == "db_url"),
        "the unset `db_url` is reported"
    );
    assert!(
        !report.unset.iter().any(|r| r.key == "pool_size"),
        "the set `pool_size` is not reported"
    );
}
