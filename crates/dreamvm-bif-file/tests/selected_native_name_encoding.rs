//! Direct selected-terminal evidence for `file:native_name_encoding/0`.

#![cfg(feature = "term-heap-kernel-migration")]

use std::sync::Arc;

use dreamvm_bif_file::{NativeNameEncoding, set_native_name_encoding};
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend, NativeCallBrand,
    RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_resources::cacerts_cache::CaCertsCache;
use dreamvm_resources::io_accounting::IoAccounting;
use dreamvm_resources::os_monitor::OsMonitorState;
use dreamvm_resources::vm_services::VmServices;
use dreamvm_resources::vm_settings::{self, VmSettings};
use erly_symbols::Atom;

struct EmptyArgs;

impl TermScopeBackend for EmptyArgs {
    fn argument_count(&self) -> usize {
        0
    }

    fn with_argument(
        &self,
        index: usize,
        _visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
    }

    fn with_argument_pair(
        &self,
        left: usize,
        _right: usize,
        _visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange {
            index: left,
            len: 0,
        })
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
    }
}

#[derive(Default)]
struct RecordingCall {
    atom: Option<Atom>,
}

impl NativeCallBackend for RecordingCall {
    fn retain_pin(
        &mut self,
        _value: dreamvm_term::RegionSetPinnedTerm,
    ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
        Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
    }

    fn install_return_argument(&mut self, _index: usize) -> bool {
        false
    }

    fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
        false
    }

    fn install_return_atom(&mut self, value: Atom) -> bool {
        self.atom = Some(value);
        true
    }

    fn install_return_build(
        &mut self,
        _arguments: &[usize],
        _pins: &[usize],
        _plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
        Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
    }

    fn install_exception(
        &mut self,
        _exception: ExceptionSpec,
        _value: Option<dreamvm_term::RegionSetPinnedTerm>,
    ) -> bool {
        false
    }
}

fn install_vm(encoding: NativeNameEncoding) {
    let settings = Arc::new(VmSettings::new());
    vm_settings::set_current(
        Arc::clone(&settings),
        Arc::new(VmServices::new()),
        Arc::new(CaCertsCache::default()),
        Arc::new(OsMonitorState::default()),
        Arc::new(IoAccounting::new()),
    );
    set_native_name_encoding(Some(encoding));
}

fn selected_native_name_encoding() -> String {
    let registration = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .find(|entry| {
            entry.native_impl == "dreamvm-bif-file"
                && entry.module == "file"
                && entry.function == "native_name_encoding"
                && entry.arity == 0
        })
        .expect("selected file:native_name_encoding/0 registration");
    let brand = NativeCallBrand::new();
    let argument_backend = EmptyArgs;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &argument_backend));
    let mut terminal = RecordingCall::default();
    let returned = {
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        matches!(
            (registration.func)(&mut call, args),
            dreamvm_bif_traits::NativeOutcome::Return(_)
        )
    };
    assert!(returned);
    terminal
        .atom
        .expect("selected terminal returns one immediate atom")
        .as_str()
        .to_owned()
}

#[test]
fn selected_terminal_reports_each_vm_local_filename_encoding() {
    install_vm(NativeNameEncoding::Latin1);
    assert_eq!(selected_native_name_encoding(), "latin1");

    install_vm(NativeNameEncoding::Utf8);
    assert_eq!(selected_native_name_encoding(), "utf8");

    vm_settings::clear_current();
}
