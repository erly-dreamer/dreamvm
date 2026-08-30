//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! `#[beam_module]` / `#[import]` generation and validation.
//!
//! Proves the macro's generated surface against the runtime types WITHOUT a
//! running VM: small mock hosts stand in for `Node` and `EnvImportHost`
//! host (the real eval round-trip against a `.beam` module is the host-runtime
//! test). What this pins:
//!
//! - the generated typed wrapper encodes args, invokes, and decodes the reply
//!   into the declared Rust type
//!   (`arith::add_blocking(&host, 2, 3, timeout) -> Ok(5)`);
//! - `#[import]` registrations reach the `inventory` set boot/reload validation
//!   walks (both `add/2` and `double/1` are collected);
//! - `validate_registered_imports` over the REAL inventory flags a missing
//!   export and defers a not-yet-loaded module;
//! - `revalidate_module` moves a target in and out of the dangling table;
//! - an `undef` host surfaces `ImportError::Undef`.

use dreamvm_nif::__private::Term;
use dreamvm_nif::imports::{
    AsyncImportHost, BeamImportRegistration, BlockingImportHost, FiberImportHost,
    ImportTargetStatus, InlineImportHost, NativeImportState, registered_imports,
};
use dreamvm_nif::{ByteList, ImportError, OwnedTerm, TermRef, beam_module, encode_to_term};

// The imported surface: an isolated import and an inline import.
#[beam_module("arith")]
mod arith {
    #[import]
    pub(super) fn add(a: i64, b: i64) -> i64;

    #[import(inline)]
    pub(super) fn double(x: i64) -> i64;

    #[import]
    pub(super) fn byte_count(values: ByteList) -> u64;
}

#[allow(non_snake_case)]
#[beam_module("wire_names")]
mod canonical_imports {
    #[import]
    pub(super) fn TCPReady() -> bool;

    #[import]
    pub(super) fn HTTP2Status(code: u16) -> bool;

    #[import]
    pub(super) fn version2ID() -> bool;

    #[import]
    pub(super) fn r#type() -> bool;

    #[import]
    pub(super) fn already_snake() -> bool;
}

/// Stands in for a real call context: decodes the pre-encoded arg terms, runs
/// the "MFA", and hands back the encoded outcome term.
struct MockHost;

impl BlockingImportHost for MockHost {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
        _timeout: std::time::Duration,
    ) -> Result<Term, ImportError> {
        match (reg.module, reg.function) {
            ("arith", "add") => {
                let a: i64 = TermRef::new(&args[0]).decode().unwrap();
                let b: i64 = TermRef::new(&args[1]).decode().unwrap();
                Ok(encode_to_term(&(a + b)))
            }
            ("arith", "double") => {
                let x: i64 = TermRef::new(&args[0]).decode().unwrap();
                Ok(encode_to_term(&(x * 2)))
            }
            ("arith", "byte_count") => {
                let values: ByteList = TermRef::new(&args[0]).decode().unwrap();
                Ok(encode_to_term(&(values.len() as u64)))
            }
            _ => Err(ImportError::Undef {
                module: reg.module.to_string(),
                function: reg.function.to_string(),
                arity: reg.arity,
            }),
        }
    }
}

impl AsyncImportHost for MockHost {
    fn invoke_import_async(
        &self,
        reg: &'static BeamImportRegistration,
        args: Vec<OwnedTerm>,
        timeout: std::time::Duration,
    ) -> impl Future<Output = Result<OwnedTerm, ImportError>> + Send + '_ {
        let args: Vec<Term> = args.into_iter().map(OwnedTerm::into_raw).collect();
        std::future::ready(
            self.invoke_import(reg, &args, timeout)
                .map(|term| OwnedTerm::from_raw(&term)),
        )
    }
}

impl FiberImportHost for MockHost {
    fn invoke_import_fiber(
        &mut self,
        reg: &BeamImportRegistration,
        args: Vec<OwnedTerm>,
        timeout: std::time::Duration,
    ) -> Result<OwnedTerm, ImportError> {
        let args: Vec<Term> = args.into_iter().map(OwnedTerm::into_raw).collect();
        self.invoke_import(reg, &args, timeout)
            .map(|term| OwnedTerm::from_raw(&term))
    }
}

struct InlineHost;

impl InlineImportHost for InlineHost {
    fn invoke_import_inline(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
    ) -> Result<Term, ImportError> {
        assert_eq!(reg.function, "double");
        let x: i64 = TermRef::new(&args[0]).decode().unwrap();
        Ok(encode_to_term(&(x * 2)))
    }
}

struct WireNameHost;

impl BlockingImportHost for WireNameHost {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        _args: &[Term],
        _timeout: std::time::Duration,
    ) -> Result<Term, ImportError> {
        assert_eq!(reg.module, "wire_names");
        Ok(encode_to_term(&true))
    }
}

/// A host that always reports the target as gone -- a stale reload dropped it.
struct UndefHost;

impl BlockingImportHost for UndefHost {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        _args: &[Term],
        _timeout: std::time::Duration,
    ) -> Result<Term, ImportError> {
        Err(ImportError::Undef {
            module: reg.module.to_string(),
            function: reg.function.to_string(),
            arity: reg.arity,
        })
    }
}

#[test]
fn blocking_import_round_trips_through_the_host() {
    let host = MockHost;
    // The generated wrapper encodes 2 and 3, invokes, and decodes the i64 reply.
    assert_eq!(
        arith::add_blocking(&host, 2, 3, std::time::Duration::from_secs(1)).unwrap(),
        5
    );
    assert_eq!(arith::double(&InlineHost, 21).unwrap(), 42);
    assert_eq!(
        arith::byte_count_blocking(
            &host,
            ByteList::from(vec![1, 2, 3]),
            std::time::Duration::from_secs(1),
        )
        .unwrap(),
        3
    );
}

#[test]
fn imports_use_canonical_function_names_without_changing_rust_wrapper_names() {
    let timeout = std::time::Duration::from_secs(1);
    assert!(canonical_imports::TCPReady_blocking(&WireNameHost, timeout).unwrap());
    assert!(canonical_imports::HTTP2Status_blocking(&WireNameHost, 200, timeout).unwrap());
    assert!(canonical_imports::version2ID_blocking(&WireNameHost, timeout).unwrap());
    assert!(canonical_imports::type_blocking(&WireNameHost, timeout).unwrap());
    assert!(canonical_imports::already_snake_blocking(&WireNameHost, timeout).unwrap());

    let mut functions: Vec<_> = registered_imports()
        .filter(|registration| registration.module == "wire_names")
        .map(|registration| (registration.function, registration.arity))
        .collect();
    functions.sort_unstable();
    assert_eq!(
        functions,
        vec![
            ("already_snake", 0),
            ("http2_status", 1),
            ("tcp_ready", 0),
            ("type", 0),
            ("version2_id", 0),
        ]
    );
}

#[test]
fn eval_import_uses_the_short_name_for_its_async_wrapper() {
    fn assert_result_future(_: impl Future<Output = Result<i64, ImportError>> + Send) {}

    assert_result_future(arith::add(
        &MockHost,
        2,
        3,
        std::time::Duration::from_secs(1),
    ));
}

#[test]
fn eval_import_generates_a_fiber_wrapper_with_a_timeout() {
    let mut host = MockHost;
    assert_eq!(
        arith::add_fiber(&mut host, 2, 3, std::time::Duration::from_secs(1),).unwrap(),
        5
    );
}

#[test]
fn a_missing_target_surfaces_as_undef() {
    let host = UndefHost;
    match arith::add_blocking(&host, 1, 1, std::time::Duration::from_secs(1)) {
        Err(ImportError::Undef {
            function, arity, ..
        }) => {
            assert_eq!(function, "add");
            assert_eq!(arity, 2);
        }
        other => panic!("expected Undef, got {other:?}"),
    }
}

#[test]
fn imports_reach_the_inventory_set() {
    let mut found: Vec<(&str, &str, u32, bool)> = registered_imports()
        .filter(|r| r.module == "arith")
        .map(|r| (r.module, r.function, r.arity, r.inline))
        .collect();
    found.sort();
    assert_eq!(
        found,
        vec![
            ("arith", "add", 2, false),
            ("arith", "byte_count", 1, false),
            ("arith", "double", 1, true),
        ],
        "all imports must be collected with their declared execution mode"
    );
}

#[test]
fn boot_validation_walks_the_real_inventory() {
    let state = NativeImportState::new(false);
    // Oracle: `arith:add/2` is exported, `arith:double/1` was dropped, and any
    // other module (from a sibling test's imports, if linked) is not loaded.
    let report = state.validate_registered_imports(|m, f, a| match (m, f, a) {
        ("arith", "add", 2) => ImportTargetStatus::Ok,
        ("arith", "double", 1) => ImportTargetStatus::MissingExport,
        ("arith", _, _) => ImportTargetStatus::MissingExport,
        _ => ImportTargetStatus::ModuleNotLoaded,
    });
    assert!(
        report.should_fail_boot(),
        "a loaded-but-missing arith:double/1 must fail boot"
    );
    assert!(
        report.missing.iter().any(|r| r.function == "double"),
        "double must be in the missing list"
    );
    // The dangling table now reflects the missing set.
    assert!(
        state
            .dangling_imports()
            .iter()
            .any(|r| r.function == "double")
    );
}

#[test]
fn reload_recheck_moves_a_target_in_and_out_of_dangling() {
    let state = NativeImportState::new(false);
    // Start from a clean, all-exported baseline so the table is empty for arith.
    state.validate_registered_imports(|_, _, _| ImportTargetStatus::Ok);
    assert!(!state.dangling_imports().iter().any(|r| r.module == "arith"));

    // A breaking reload of `arith` drops `double/1`: it lands in the table.
    let now_dangling = state.revalidate_module("arith", |_, f, _| {
        if f == "double" {
            ImportTargetStatus::MissingExport
        } else {
            ImportTargetStatus::Ok
        }
    });
    assert!(now_dangling.iter().any(|r| r.function == "double"));
    assert!(
        state
            .dangling_imports()
            .iter()
            .any(|r| r.function == "double")
    );

    // A fixing reload restores `double/1`: it leaves the table.
    let now_dangling = state.revalidate_module("arith", |_, _, _| ImportTargetStatus::Ok);
    assert!(now_dangling.is_empty());
    assert!(
        !state
            .dangling_imports()
            .iter()
            .any(|r| r.function == "double")
    );
}

#[test]
fn diagnostics_and_strict_mode_are_isolated_between_vm_states() {
    let vm_a = NativeImportState::new(true);
    let vm_b = NativeImportState::new(false);

    vm_a.revalidate_module("arith", |_, f, _| {
        if f == "double" {
            ImportTargetStatus::MissingExport
        } else {
            ImportTargetStatus::Ok
        }
    });

    assert!(vm_a.strict_imports());
    assert!(!vm_b.strict_imports());
    assert!(
        vm_a.dangling_imports()
            .iter()
            .any(|r| r.function == "double")
    );
    assert!(vm_b.dangling_imports().is_empty());
}
