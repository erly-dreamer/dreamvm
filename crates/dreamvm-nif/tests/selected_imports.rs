//! Selected generated-import ownership and `Send` contract.

#![cfg(all(feature = "term-heap-kernel-migration", feature = "derive"))]

use std::future::Future;
use std::time::Duration;

use dreamvm_nif::imports::{
    AsyncImportHost, BeamImportRegistration, BlockingImportHost, FiberImportHost,
};
use dreamvm_nif::{
    ImportError, OwnedTerm, SelectedEncodeRecipe, SelectedEncodeSource, beam_module,
};

#[beam_module("selected_import_probe")]
mod probe {
    #[import]
    pub(super) fn add(left: i64, right: i64) -> i64;
}

struct SelectedHost;

fn answer(args: usize) -> Result<OwnedTerm, ImportError> {
    assert_eq!(args, 2, "generated wrapper preserves import arity");
    OwnedTerm::portable_small(42).map_err(|_| ImportError::EncodingUnavailable)
}

impl BlockingImportHost for SelectedHost {
    fn invoke_import(
        &self,
        registration: &BeamImportRegistration,
        args: Vec<SelectedEncodeSource>,
        _timeout: Duration,
    ) -> Result<OwnedTerm, ImportError> {
        assert_eq!(registration.function, "add");
        answer(args.len())
    }
}

impl AsyncImportHost for SelectedHost {
    fn invoke_import_async(
        &self,
        registration: &'static BeamImportRegistration,
        args: Vec<SelectedEncodeSource>,
        _timeout: Duration,
    ) -> impl Future<Output = Result<OwnedTerm, ImportError>> + Send + '_ {
        assert_eq!(registration.function, "add");
        std::future::ready(answer(args.len()))
    }
}

impl FiberImportHost for SelectedHost {
    fn invoke_import_fiber(
        &mut self,
        registration: &BeamImportRegistration,
        args: Vec<SelectedEncodeRecipe>,
        _timeout: Duration,
    ) -> Result<OwnedTerm, ImportError> {
        assert_eq!(registration.function, "add");
        answer(args.len())
    }
}

#[test]
fn generated_selected_blocking_and_fiber_imports_decode_owned_results() {
    let mut host = SelectedHost;
    let timeout = Duration::from_secs(1);
    assert_eq!(probe::add_blocking(&host, 7, 35, timeout).unwrap(), 42);
    assert_eq!(probe::add_fiber(&mut host, 7, 35, timeout).unwrap(), 42);
}

#[test]
fn generated_selected_async_import_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}

    let host = SelectedHost;
    let future = probe::add(&host, 7, 35, Duration::from_secs(1));
    assert_send(&future);
    drop(future);
}
