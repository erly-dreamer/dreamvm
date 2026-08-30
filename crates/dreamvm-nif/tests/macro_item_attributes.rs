//! Default-backend legacy conversion coverage.
#![deny(missing_docs)]
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Visibility and documentation contracts for generated import and app-env items.

use dreamvm_nif::__private::Term;
use dreamvm_nif::app_env::{AppEnvError, AppEnvHost, AppEnvLookupError};
use dreamvm_nif::imports::{BeamImportRegistration, BlockingImportHost};
use dreamvm_nif::{ImportError, TermRef, app_env, beam_module, encode_to_term};

/// Public typed calls into the test BEAM module.
#[beam_module("macro_item_attributes")]
pub mod beam_api {
    /// Add one to `value` in BEAM.
    #[import]
    pub fn increment(value: i64) -> i64;
}

/// Public typed application configuration.
#[app_env("macro_item_attributes")]
pub mod config {
    /// Read the configured worker count.
    #[env]
    pub fn workers() -> u64;
}

struct Host;

impl BlockingImportHost for Host {
    fn invoke_import(
        &self,
        _registration: &BeamImportRegistration,
        args: &[Term],
        _timeout: std::time::Duration,
    ) -> Result<Term, ImportError> {
        let value = TermRef::new(&args[0]).decode::<i64>().expect("integer arg");
        Ok(encode_to_term(&(value + 1)))
    }
}

impl AppEnvHost for Host {
    fn get_env(&self, _app: &str, _key: &str) -> Result<Option<Term>, AppEnvLookupError> {
        Ok(Some(encode_to_term(&4_u64)))
    }
}

#[test]
fn documented_public_items_remain_public_and_callable() -> Result<(), AppEnvError> {
    assert_eq!(
        beam_api::increment_blocking(&Host, 41, std::time::Duration::from_secs(1))
            .expect("import succeeds"),
        42
    );
    assert_eq!(config::workers(&Host)?, 4);
    Ok(())
}
