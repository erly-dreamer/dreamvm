use dreamvm_nif::__private::Term;
use dreamvm_nif::app_env::{AppEnvHost, AppEnvLookupError};
use dreamvm_nif::imports::{BeamImportRegistration, BlockingImportHost};
use dreamvm_nif::{ImportError, app_env, beam_module};

#[beam_module("macro_private_items")]
pub mod beam_api {
    #[import]
    fn hidden() -> i64;
}

#[app_env("macro_private_items")]
pub mod config {
    #[env]
    fn hidden() -> u64;
}

struct Host;

impl BlockingImportHost for Host {
    fn invoke_import(
        &self,
        _registration: &BeamImportRegistration,
        _args: &[Term],
        _timeout: std::time::Duration,
    ) -> Result<Term, ImportError> {
        unreachable!()
    }
}

impl AppEnvHost for Host {
    fn get_env(&self, _app: &str, _key: &str) -> Result<Option<Term>, AppEnvLookupError> {
        Ok(None)
    }
}

fn main() {
    let _ = beam_api::hidden_blocking(&Host, std::time::Duration::from_secs(1));
    let _ = config::hidden(&Host);
}
