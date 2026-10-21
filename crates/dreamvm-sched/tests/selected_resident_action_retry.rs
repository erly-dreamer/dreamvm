//! Executable retry evidence for selected resident Action ownership.

#![cfg(all(feature = "beam", feature = "test-observability"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
    NifCallTermDocument,
};
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    EntryPoint, ProcessKernel, RootRustHostConfig, RunResult, Scheduler, SchedulerSet,
};
use dreamvm_term::{DecodedExecutionWord, OwnedTerm, execution_word_proof};
use erly_symbols::Atom;

#[test]
fn resident_action_retry_retains_one_exact_front_until_next_run() {
    fn fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut bif_table = BifTable::new();
    bif_table.extend_entries(dreamvm_bif_erlang::CANONICAL_BIFS.iter().map(
        |&(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: fixture_bif,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        },
    ));
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
        .expect("parse purge_live_frame.beam");
    let module = dreamvm_ir::lower(&repr, &bif_table).expect("lower purge_live_frame.beam");
    let mut primary =
        Scheduler::new(AtomTable::default(), bif_table).expect("qualified test VM clock");
    let module = primary
        .activate_portable_module(Arc::new(module))
        .expect("activate the parked-process fixture");
    let set = SchedulerSet::build(primary, 2);
    let mut schedulers = set.into_schedulers();
    let mut sender = schedulers.remove(0);
    let mut receiver = schedulers.remove(0);
    let function = receiver.atom_table().intern("park").expect("intern park");
    let target = receiver.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert!(matches!(
        receiver.run_one(),
        RunResult::Waiting(ref waiting) if waiting == &target
    ));
    for _ in 0..64 {
        if matches!(receiver.run_one(), RunResult::Drained) {
            break;
        }
    }
    assert!(matches!(receiver.run_one(), RunResult::Drained));
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut sender,
        &target,
        Arc::new(NifCallTermDocument::Atom(Atom::known(
            "resident_action_front",
        ))),
    ));
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut sender,
        &target,
        Arc::new(NifCallTermDocument::Atom(Atom::known(
            "resident_action_suffix",
        ))),
    ));
    ProcessKernel::test_force_next_selected_resident_action_install_retry();
    let first = receiver.run_one();
    assert!(
        matches!(
            first,
            RunResult::ResidentActionWait(ref waiting) if waiting == &target
        ),
        "one blocked Action remains visible to the scheduler owner: {first:?}"
    );
    assert_eq!(
        receiver.test_with_resident(&target, |process| process.inbox.message_len()),
        Some(0),
        "the retry leaves the exact staged front uninstalled"
    );

    assert!(matches!(
        receiver.run_one(),
        RunResult::Waiting(ref waiting) if waiting == &target
    ));
    assert_eq!(
        receiver.test_with_resident(&target, |process| process.inbox.message_len()),
        Some(2),
        "the next owner turn installs the retained front and suffix exactly once"
    );

    let front = receiver
        .atom_table()
        .intern("resident_action_front")
        .expect("intern front")
        .index();
    let suffix = receiver
        .atom_table()
        .intern("resident_action_suffix")
        .expect("intern suffix")
        .index();
    let proof = execution_word_proof();
    let observed = receiver
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process.inbox.reset_save();
            let mut word = proof.nil();
            let front_candidate = process
                .inbox
                .install_current_resident_receive_candidate(&mut word)
                .expect("front receive candidate remains exact")
                .expect("front receive candidate is present");
            let first = proof
                .classify_public(word)
                .expect("front receive candidate is public");
            process
                .inbox
                .advance_resident_receive_candidate(&front_candidate)
                .expect("advance past exact front");
            let suffix_candidate = process
                .inbox
                .install_current_resident_receive_candidate(&mut word)
                .expect("suffix receive candidate remains exact")
                .expect("suffix receive candidate is present");
            let second = proof
                .classify_public(word)
                .expect("suffix receive candidate is public");
            process
                .inbox
                .advance_resident_receive_candidate(&suffix_candidate)
                .expect("advance past exact suffix");
            let no_replay = process
                .inbox
                .install_current_resident_receive_candidate(&mut word)
                .expect("receive cursor remains valid")
                .is_none();
            process.inbox.reset_save();
            (first, second, no_replay)
        })
        .expect("target remains resident");
    assert_eq!(
        observed,
        (
            DecodedExecutionWord::Atom(front),
            DecodedExecutionWord::Atom(suffix),
            true,
        ),
        "the retried Action retains the exact ordered payloads with no replay"
    );

    let mut drained = false;
    for _ in 0..4 {
        let result = receiver.run_one();
        assert_eq!(
            receiver.test_with_resident(&target, |process| process.inbox.message_len()),
            Some(2),
            "a completed Action cannot replay either source"
        );
        if matches!(result, RunResult::Drained) {
            drained = true;
            break;
        }
    }
    assert!(
        drained,
        "the unmatched-message cursor settles after the completed Action"
    );
}

#[test]
fn rust_host_action_retry_retains_rooted_front_until_exact_inventory_install() {
    fn fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    struct RecordingHost(Arc<AtomicUsize>);

    impl RustProcess for RecordingHost {
        fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }
    }

    let mut bif_table = BifTable::new();
    bif_table.extend_entries(dreamvm_bif_erlang::CANONICAL_BIFS.iter().map(
        |&(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: fixture_bif,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        },
    ));
    let primary = Scheduler::new(AtomTable::default(), bif_table).expect("qualified test VM clock");
    let set = SchedulerSet::build(primary, 2);
    let mut schedulers = set.into_schedulers();
    let mut sender = schedulers.remove(0);
    let mut receiver = schedulers.remove(0);
    let deliveries = Arc::new(AtomicUsize::new(0));
    let target = receiver
        .admit_root_rust_host(
            RecordingHost(Arc::clone(&deliveries)),
            RootRustHostConfig::new(SpawnOpts::default(), "rooted-action-retry"),
        )
        .expect("the selected Rust host admits under resident authority");

    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut sender,
        &target,
        Arc::new(NifCallTermDocument::Atom(Atom::known(
            "rust_host_rooted_front",
        ))),
    ));
    ProcessKernel::test_force_next_selected_resident_action_install_retry();

    let first = receiver.run_one();
    assert!(
        matches!(first, RunResult::ResidentActionWait(ref waiting) if waiting == &target),
        "one refused RustHost install retains the exact Action: {first:?}"
    );
    assert_eq!(deliveries.load(Ordering::SeqCst), 0);
    receiver
        .test_with_resident(&target, |process| {
            assert!(process.has_staged_arrival());
            assert_eq!(process.inbox.message_len(), 0);
        })
        .expect("the refused Rust host retains its staged source");

    // The retained General Service owns its retry deadline. Drive its actual
    // idle wait instead of assuming a fixed number of slots advances time.
    assert!(matches!(receiver.run(), RunResult::Drained));
    assert_eq!(
        deliveries.load(Ordering::SeqCst),
        1,
        "the released RustHost inventory installs and dispatches exactly once"
    );
    receiver
        .test_with_resident(&target, |process| {
            assert!(!process.has_staged_arrival());
            assert_eq!(process.inbox.message_len(), 0);
        })
        .expect("the live Rust host consumed the installed message");

    for _ in 0..4 {
        let _ = receiver.run_one();
    }
    assert_eq!(
        deliveries.load(Ordering::SeqCst),
        1,
        "a completed RustHost Action cannot replay its rooted source"
    );
}
