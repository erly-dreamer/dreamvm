//! Real-BEAM differential for the selected `erlang:memory/0,1` producer.
//!
//! The test executable installs the observing System allocator and certifies
//! only its own scheduler's accounting context. Production VM construction
//! continues to report `notsup` until its context integration is certified.

#[cfg(not(feature = "jemalloc-provider"))]
use std::alloc::System;
use std::{path::Path, process::Command, sync::Arc};

use dreamvm_atom_table::AtomTable;
use dreamvm_sched::{EntryPoint, Scheduler, SpawnOpts};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;

#[path = "support/selected_value.rs"]
mod selected_value;

// Run against both providers: the system backend (slim index) by default, the
// jemalloc origin arenas with `--features jemalloc-provider`.
#[cfg(not(feature = "jemalloc-provider"))]
#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<System> = dreamvm_alloc::Allocator::system();

#[cfg(feature = "jemalloc-provider")]
#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("ETF hex byte"))
        .collect()
}

fn otp_result(erl: &Path, fixture_dir: &Path) -> Term {
    let output = Command::new(erl)
        .arg("-noshell")
        .arg("-pz")
        .arg(fixture_dir)
        .arg("-eval")
        .arg(
            "Bin = term_to_binary(memory_query_parity:run()), ".to_owned()
                + "io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        )
        .output()
        .expect("run pinned OTP memory fixture");
    assert!(
        output.status.success(),
        "pinned OTP memory fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle output is UTF-8");
    let hex = stdout.lines().last().expect("OTP emitted memory ETF hex");
    erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP memory ETF")
}

#[test]
fn memory_query_structure_and_errors_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let expected = otp_result(&erl, &fixture_dir);

    let mut scheduler = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in otp.ebin_dirs().expect("pinned OTP code path") {
        scheduler.code_path_mut().add_pathz(ebin);
    }
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("memory_query_parity"))
            .expect("parse pinned memory fixture");
    let module =
        dreamvm_ir::lower(&repr, &dreamvm::build_bif_table()).expect("lower pinned memory fixture");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate pinned memory fixture");

    let observation = ALLOCATOR
        .observe_global()
        .expect("the test executable installs the observing allocator");
    scheduler
        .vm_registries()
        .memory_accounting
        .certify_complete_contexts(observation);
    let function = scheduler.atom_table().intern("run").expect("intern run");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let actual = scheduler
        .run_entry(&pid)
        .unwrap_or_else(|error| panic!("memory_query_parity:run/0 failed: {error:?}"));
    assert_eq!(
        selected_value::into_etf(actual),
        expected,
        "memory categories, same-snapshot values, retained list traversal, and error terminals"
    );
}

#[test]
fn supplied_account_covers_facade_construction_calls_and_code_retirement() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let expected = otp_result(&erl, &fixture_dir);
    let account = dreamvm_alloc::VmAccounting::new();
    account.certify_complete_contexts(
        ALLOCATOR
            .observe_global()
            .expect("the test's actual global provider must be observed"),
    );
    let mut vm =
        dreamvm::Vm::with_atom_limit_and_accounting(dreamvm::AtomLimit::default(), account.clone());
    let mut code_path = dreamvm::CodePath::default();
    for ebin in otp.ebin_dirs().expect("pinned OTP code path") {
        code_path.add_pathz(ebin);
    }
    vm.configure_code_path(code_path);
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("memory_query_parity"))
        .expect("load pinned fixture under the original Code account");
    let constructed = account.snapshot().expect("qualified test accounting");
    assert!(
        constructed.atom > 0,
        "atom construction uses the supplied account"
    );
    assert!(
        constructed.code > 0,
        "loaded code uses the supplied account"
    );
    for _ in 0..2 {
        let actual = vm
            .run_scheduled_etf("memory_query_parity", "run", &[])
            .expect("every seeded scheduler retains the qualified original account");
        assert_eq!(selected_value::into_etf(actual), expected);
    }
    let before_drop = account
        .snapshot()
        .expect("qualified accounting before teardown");
    drop(vm);
    let after_drop = account.snapshot().expect("retained accounting owner");
    // Process-static parsed boot fixtures and immortal atom backing retain
    // their original producer's charge. Facade-owned code must still retire.
    assert!(
        after_drop.code < before_drop.code,
        "facade code retires without discarding shared origins: before={}, after={}",
        before_drop.code,
        after_drop.code
    );
}
