//! Real-BEAM inbox roots survive self-GC alongside an owned monitor signal.
//!
//! The message and monitor reason retain compound list payloads. Both arrive
//! before the receiver runs its explicit GC, then the real receive instructions
//! return the intact message and DOWN envelope through the owned exit boundary.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_resources::cross_sched::{CrossSchedMonitorObject, CrossSchedSignal};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

use dreamvm_term::collection_allocation_observation::{
    CollectionAllocationPhase, CollectionAllocationSnapshot,
};
static PHASES: std::sync::Mutex<[Option<(CollectionAllocationSnapshot, AllocatorObservation)>; 5]> =
    std::sync::Mutex::new([None; 5]);
fn record_collection(snapshot: CollectionAllocationSnapshot) {
    if snapshot.kind != dreamvm_term::RegionSetCollectionKind::Full {
        return;
    }
    let index = match snapshot.phase {
        CollectionAllocationPhase::Begin => 0,
        CollectionAllocationPhase::Prepared => 1,
        CollectionAllocationPhase::Committed => 2,
        CollectionAllocationPhase::Retired => 3,
        CollectionAllocationPhase::Settled => 4,
    };
    let mut phases = PHASES.lock().unwrap();
    if phases[4].is_some() {
        return;
    }
    // Retain one complete collection, never combine partial observations from
    // different attempts or overwrite the pre-receive collection during drain.
    // A Full that begins and settles without preparing (a pressure collection
    // that only restores its retained seat) is such a partial attempt: drop it
    // and wait for the next Begin.
    if index == 0 {
        *phases = [None; 5];
    } else if index != phases.iter().filter(|phase| phase.is_some()).count() {
        *phases = [None; 5];
        return;
    }
    phases[index] = Some((snapshot, AllocatorObservation::capture()));
}

// Allocator diagnostics for the synchronous collection phases. Final lifetime
// assertions use the original VM account, including activation worker requests.
// Global statistics include all allocator users; thread totals are cumulative
// usable-byte allocations/deallocations on the invoking scheduler thread.
#[derive(Clone, Copy, Debug)]
struct AllocatorObservation {
    thread_allocated: u64,
    thread_deallocated: u64,
    global_allocated: usize,
    global_active: usize,
}

impl AllocatorObservation {
    fn capture() -> Self {
        tikv_jemalloc_ctl::epoch::advance().expect("refresh allocator statistics");
        Self {
            thread_allocated: tikv_jemalloc_ctl::thread::allocatedp::read()
                .expect("current-thread allocated counter")
                .get(),
            thread_deallocated: tikv_jemalloc_ctl::thread::deallocatedp::read()
                .expect("current-thread deallocated counter")
                .get(),
            global_allocated: tikv_jemalloc_ctl::stats::allocated::read()
                .expect("allocator-wide live usable bytes"),
            global_active: tikv_jemalloc_ctl::stats::active::read()
                .expect("allocator-wide active-page bytes"),
        }
    }

    fn allocated_since(self, baseline: Self) -> u64 {
        self.thread_allocated
            .checked_sub(baseline.thread_allocated)
            .expect("bounded thread allocation counter does not wrap")
    }

    fn deallocated_since(self, baseline: Self) -> u64 {
        self.thread_deallocated
            .checked_sub(baseline.thread_deallocated)
            .expect("bounded thread deallocation counter does not wrap")
    }
}

#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

const FIXTURE: &str = "selected_inbox_timer_authority";

fn activate_fixture(scheduler: &mut Scheduler) -> Arc<ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse real inbox fixture");
    let environment = scheduler.arc_environment();
    let module =
        lower(&repr, environment.bifs.bif_table.as_ref()).expect("lower real inbox fixture");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate real inbox fixture once")
}

fn spawn_entry(
    scheduler: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    function: &str,
) -> dreamvm_term::Pid {
    let function = scheduler.atom_table().intern(function).expect("entry atom");
    scheduler.spawn_activated_module(
        Arc::clone(module),
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    )
}

fn run_payload(
    scheduler: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    function: &str,
) -> OwnedTerm {
    let pid = spawn_entry(scheduler, module, function);
    for _ in 0..200 {
        if let RunResult::Exited(exited, reason, result) = scheduler.run_one()
            && exited == pid
        {
            assert!(
                matches!(reason, SchedulerExitReason::Normal),
                "unexpected exit: {reason:?}"
            );
            return result;
        }
    }
    panic!("real payload producer {function} did not complete");
}

struct DownIdentity {
    reference: dreamvm_term::Ref,
    object: dreamvm_term::Pid,
    references: usize,
    pids: usize,
}
impl OwnedTermVisitor for DownIdentity {
    type Error = &'static str;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Reference(reference) => {
                if reference != self.reference {
                    return Err("DOWN reference changed");
                }
                self.references += 1;
            }
            OwnedTermVisitEvent::Pid(object) => {
                if object != self.object {
                    return Err("DOWN object changed");
                }
                self.pids += 1;
            }
            _ => {}
        }
        Ok(())
    }
}

fn assert_pinned_fixture_semantics() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP installation");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         Self=self(), Self!{FIXTURE}:message(), \
         {{Pid,Ref}}=spawn_monitor(fun()->exit({FIXTURE}:reason()) end), \
         B={FIXTURE}:shared_binary(), [Self!B || _ <- lists:seq(1,16)], \
         {{{{msg_tag,[10,20,30]}},{{'DOWN',Ref,process,Pid,{{down_reason,[10,20,30]}}}},Bs}}={FIXTURE}:inbox_gc(), \
         true=Bs=:=lists:duplicate(16,B), \
         K={FIXTURE}:nested_graph(), \
         Q=spawn(fun()->Self!{{shrunk,{FIXTURE}:inbox_shrink()}} end), \
         Q!K, Q!shrink, Q!release, receive {{shrunk,K}}->ok end, \
         T={FIXTURE}:arm(60000), true=is_reference(T), \
         R={FIXTURE}:read_timer(T), true=is_integer(R), true=R>0, \
         C={FIXTURE}:cancel_timer(T), true=is_integer(C), true=C>0, \
         false={FIXTURE}:read_timer(T), \
         A={FIXTURE}:arm(60000), {{cancel_timer,A,N}}={FIXTURE}:async_cancel(A), \
         true=is_integer(N), true=N>0, io:format(\"ok~n\"), halt().",
        fixture.display(),
    );
    let output = std::process::Command::new("timeout")
        .arg("10s")
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run bounded pinned OTP fixture oracle");
    assert!(
        output.status.success(),
        "OTP fixture oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"ok\n");
}

fn run_inbox_backlog_lifetime() -> (OwnedTerm, dreamvm_alloc::VmAccounting) {
    let accounting = dreamvm_alloc::VmAccounting::new();
    accounting.certify_complete_contexts(GLOBAL.observe_global().expect("installed observer"));
    let _scope = accounting
        .context(dreamvm_alloc::AllocationCategory::Other)
        .enter();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    // OTP erlang.erl:garbage_collect/0 calls the selected
    // erts_internal:garbage_collect(major) process BIF.
    let erlang = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse pinned OTP erlang wrapper");
    let erlang = lower(&erlang, &bifs).expect("lower pinned OTP erlang wrapper");
    let mut scheduler = Scheduler::with_shared_state_and_accounting(
        Arc::new(AtomTable::default()),
        bifs,
        Arc::new(dreamvm_logging::Backend::default()),
        None,
        None,
        Default::default(),
        accounting.clone(),
    )
    .expect("qualified test VM clock");
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate ordinary erlang self-GC wrapper");
    let module = activate_fixture(&mut scheduler);
    let message = run_payload(&mut scheduler, &module, "message");
    let reason = run_payload(&mut scheduler, &module, "reason");
    let shared = run_payload(&mut scheduler, &module, "shared_binary");
    let expected_message = dreamvm_etf::owned_to_etf(message.clone()).expect("export message");
    let expected_reason = dreamvm_etf::owned_to_etf(reason.clone()).expect("export reason");
    let target = spawn_entry(&mut scheduler, &module, "target");
    let receiver = spawn_entry(&mut scheduler, &module, "inbox_gc");
    let monitor_ref = scheduler
        .vm_identity_domain()
        .mint_ref([77, 0, 0])
        .expect("local monitor reference");
    scheduler.test_with_resident_ops(|residents| {
        residents
            .monitor(&receiver, &target, monitor_ref.clone())
            .expect("admit the exact monitor origin");
    });
    assert!(scheduler.test_deliver_owned_message(&receiver, message));
    for _ in 0..16 {
        // The same immutable binary source is retained by each backlog item.
        // Allocator totals count its physical allocation once, unlike vheap
        // manifest charges. Include its original production in this lifetime.
        assert!(scheduler.test_deliver_owned_message(&receiver, shared.clone()));
    }
    scheduler
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MonitorDown {
            target: receiver.clone(),
            mref: monitor_ref.clone(),
            object: CrossSchedMonitorObject::Pid(target.clone()),
            reason,
        });

    // All original shared sources and the signal are accepted before the
    // receiver starts. The first Full therefore sees the queued backlog,
    // whether allocation pressure runs it just before the explicit major GC.
    *PHASES.lock().unwrap() = [None; 5];
    let mut result = None;
    let mut last_result = String::new();
    for _ in 0..200 {
        let iteration = scheduler.run_one();
        last_result = format!("{iteration:?}");
        match iteration {
            RunResult::Exited(exited, reason, value) if exited == receiver => {
                assert!(
                    matches!(reason, SchedulerExitReason::Normal),
                    "unexpected exit: {reason:?}"
                );
                result = Some(value);
                break;
            }
            RunResult::Exception(
                exited,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if exited == receiver => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "inbox receiver raised {class:?} {flags:?}: reason={:?}, stacktrace={:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(exited, error) if exited == receiver => {
                panic!("inbox receiver failed: {error:?}")
            }
            _ => {}
        }
    }
    let result = result.unwrap_or_else(|| {
        let retained = scheduler.test_with_resident(&receiver, |process| {
            (
                process.status.clone(),
                process.inbox.message_len(),
                process.inbox.signal_len(),
                process.has_staged_arrival(),
            )
        });
        panic!(
            "real inbox receiver did not complete: last={last_result}, exact resident={retained:?}"
        );
    });
    let mut identity = DownIdentity {
        reference: monitor_ref,
        object: target,
        references: 0,
        pids: 0,
    };
    result
        .clone()
        .visit_consuming(&mut identity)
        .unwrap_or_else(|_| panic!("preserve exact monitor identities"));
    assert_eq!(identity.references, 1);
    assert_eq!(identity.pids, 1);
    let exported = dreamvm_etf::owned_to_etf(result.clone()).expect("export surviving graph");
    let EtfTerm::Tuple(fields) = &exported else {
        panic!("receiver returns message and DOWN")
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], expected_message);
    let EtfTerm::Tuple(down) = &fields[1] else {
        panic!("monitor signal folds into DOWN")
    };
    assert_eq!(down.len(), 5);
    assert_eq!(down[0], EtfTerm::Atom(Atom::known("DOWN")));
    assert_eq!(down[2], EtfTerm::Atom(Atom::known("process")));
    assert_eq!(down[4], expected_reason);
    let EtfTerm::List {
        elements: backlog,
        tail,
    } = &fields[2]
    else {
        panic!("drained binary backlog");
    };
    assert!(matches!(tail.as_ref(), EtfTerm::Nil));
    assert_eq!(backlog.len(), 16);
    for binary in backlog {
        assert_eq!(binary, &EtfTerm::Binary(vec![42; 65536]));
    }
    // Activation workers allocate code that the scheduler thread retires.
    // The original VM account follows those blocks across threads, unlike
    // scheduler-thread jemalloc totals. Keep it through final detached death.
    drop(scheduler);
    (result, accounting)
}

// This case needs the last complete Full at each explicit receive boundary:
// allocation pressure can also collect while constructing the transient graph.
fn record_latest_collection(snapshot: CollectionAllocationSnapshot) {
    if snapshot.kind == dreamvm_term::RegionSetCollectionKind::Full
        && snapshot.phase == CollectionAllocationPhase::Begin
    {
        *PHASES.lock().unwrap() = [None; 5];
    }
    record_collection(snapshot);
}

fn run_assembled_shrink_lifetime() -> (OwnedTerm, dreamvm_alloc::VmAccounting) {
    let accounting = dreamvm_alloc::VmAccounting::new();
    accounting.certify_complete_contexts(GLOBAL.observe_global().expect("installed observer"));
    let _scope = accounting
        .context(dreamvm_alloc::AllocationCategory::Other)
        .enter();
    let entry_alloc = AllocatorObservation::capture();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let erlang = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse pinned self-GC wrapper");
    let erlang = lower(&erlang, &bifs).expect("lower pinned self-GC wrapper");
    let mut scheduler = Scheduler::with_shared_state_and_accounting(
        Arc::new(AtomTable::default()),
        bifs,
        Arc::new(dreamvm_logging::Backend::default()),
        None,
        None,
        Default::default(),
        accounting.clone(),
    )
    .expect("qualified test VM clock");
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate self-GC");
    let module = activate_fixture(&mut scheduler);
    let keep = run_payload(&mut scheduler, &module, "nested_graph");
    let expected = dreamvm_etf::owned_to_etf(keep.clone()).expect("nested map manifest");
    let shrink = run_payload(&mut scheduler, &module, "shrink_signal");
    let release = run_payload(&mut scheduler, &module, "release_signal");
    let receiver = spawn_entry(&mut scheduler, &module, "inbox_shrink");
    assert!(scheduler.test_deliver_owned_message(&receiver, keep));
    let wait_for_collection = |scheduler: &mut Scheduler, function: &str, arity: u32| {
        for _ in 0..200 {
            let outcome = scheduler.run_one();
            assert!(
                !matches!(
                    outcome,
                    RunResult::Exception(_, _) | RunResult::Exited(_, _, _)
                ),
                "receiver must stay alive at collection boundary: {outcome:?}"
            );
            let settled = PHASES.lock().unwrap()[4].is_some();
            // A service wait during transient construction or the GC wrapper
            // is not the fixture's receive boundary after its explicit Full.
            if settled && scheduler.test_at_receive_boundary(&receiver, FIXTURE, function, arity) {
                return std::mem::take(&mut *PHASES.lock().unwrap())
                    .map(|phase| phase.expect("complete ordinary Full"));
            }
        }
        panic!("receiver did not reach its live full-GC boundary");
    };
    *PHASES.lock().unwrap() = [None; 5];
    let peak = wait_for_collection(&mut scheduler, "peak_phase", 2);
    let peak_heap = scheduler
        .test_selected_process_heap_observation(&receiver)
        .unwrap();
    assert_eq!(
        peak_heap.allocated_backing_bytes, peak[4].0.candidate_bytes,
        "the published heap extent excludes the retired source and candidate overlap"
    );
    let peak_usable = AllocatorObservation::capture();
    let gross_upper = peak_usable
        .allocated_since(entry_alloc)
        .checked_mul(2)
        .unwrap();
    assert!(
        gross_upper >= (peak[1].0.source_bytes + peak[1].0.candidate_bytes) as u64,
        "scope-born usable requests cover source/candidate coexistence"
    );
    assert!(scheduler.test_deliver_owned_message(&receiver, shrink));
    let shrunk = wait_for_collection(&mut scheduler, "shrink_phase", 1);
    let shrunk_usable = AllocatorObservation::capture();
    let shrunk_heap = scheduler
        .test_selected_process_heap_observation(&receiver)
        .unwrap();
    assert_eq!(
        shrunk_heap.allocated_backing_bytes, shrunk[4].0.candidate_bytes,
        "the surviving original heap reports only its published backing"
    );
    eprintln!(
        "alive Full observations: peak={peak_heap:?}; retained={shrunk_heap:?}; requested={} -> {}",
        peak[4].0.candidate_bytes, shrunk[4].0.candidate_bytes
    );
    assert!(
        shrunk_heap.live_words < peak_heap.live_words,
        "ordinary Full removes the discarded graph while the receiver stays alive"
    );
    // Full retains admitted young/cold reserve. Record its physical floor
    // rather than imposing hibernate compaction on ordinary collection.
    assert!(
        shrunk[4].0.candidate_bytes <= peak[4].0.candidate_bytes,
        "shrinking live roots does not grow physical requested backing"
    );
    eprintln!(
        "alive Full: live words {} -> {}; requested candidate {} -> {}",
        peak_heap.live_words,
        shrunk_heap.live_words,
        peak[4].0.candidate_bytes,
        shrunk[4].0.candidate_bytes
    );
    for phases in [&peak, &shrunk] {
        assert_eq!(phases[1].0.source_bytes, phases[0].0.source_bytes);
        assert_eq!(phases[3].0.source_bytes, 0);
        assert_eq!(phases[4].0.candidate_bytes, phases[1].0.candidate_bytes);
    }
    assert!(
        shrunk_usable.deallocated_since(peak_usable) > 0,
        "alive shrinking retires scope-born usable allocation"
    );
    assert!(scheduler.test_deliver_owned_message(&receiver, release));
    for _ in 0..200 {
        match scheduler.run_one() {
            RunResult::Exited(pid, reason, value) if pid == receiver => {
                assert!(matches!(reason, SchedulerExitReason::Normal));
                assert_eq!(dreamvm_etf::owned_to_etf(value.clone()).unwrap(), expected);
                drop(scheduler);
                return (value, accounting);
            }
            RunResult::Exception(pid, error) if pid == receiver => {
                panic!("shrinking receiver failed: {error:?}");
            }
            _ => {}
        }
    }
    panic!("shrinking receiver did not drain its retained graph");
}

#[test]
fn heap_message_and_signal_coexist_in_inbox_across_self_gc() {
    assert_pinned_fixture_semantics();
    GLOBAL
        .observe_global()
        .expect("installed observing allocator");
    let _ = AllocatorObservation::capture();
    drop(run_inbox_backlog_lifetime());
    let _observer =
        dreamvm_term::collection_allocation_observation::observe_collection_allocations(
            record_collection,
        )
        .unwrap_or_else(|_| panic!("isolated test owns its collection observer"));
    let baseline = AllocatorObservation::capture();
    let (output, accounting) = run_inbox_backlog_lifetime();
    let held = AllocatorObservation::capture();
    let phases = std::mem::take(&mut *PHASES.lock().unwrap());
    let [
        (begin, _),
        (prepared, prepared_alloc),
        (committed, _),
        (retired, retired_alloc),
        (settled, settled_alloc),
    ] = phases.map(|phase| phase.expect("major GC phases"));
    assert_eq!(begin.candidate_bytes, 0);
    assert_eq!(prepared.source_bytes, begin.source_bytes);
    assert_eq!(prepared.source_bytes, committed.source_bytes);
    assert_eq!(prepared.candidate_bytes, committed.candidate_bytes);
    assert_eq!(retired.source_bytes, 0);
    assert_eq!(settled.source_bytes, 0);
    assert_eq!(retired.candidate_bytes, prepared.candidate_bytes);
    assert_eq!(settled.candidate_bytes, prepared.candidate_bytes);
    // Collection requests occur on this scheduler thread. Twice its gross
    // usable requests conservatively covers old/new realloc overlap; B5
    // capacities below are requested bytes, not per-owner usable observations.
    let upper = held.allocated_since(baseline).checked_mul(2).unwrap();
    assert!(upper >= (prepared.source_bytes + prepared.candidate_bytes) as u64);
    assert!(
        accounting.snapshot().unwrap().total > 0,
        "detached backlog retains its original VM allocation after scheduler death"
    );
    drop(output);
    assert_eq!(
        accounting.snapshot().unwrap().total,
        0,
        "every original VM allocation retires after final detached output"
    );
    eprintln!(
        "majorGC requested source={} candidate={}; usable gross overlap upper={upper}; shared payload allocated once",
        prepared.source_bytes, prepared.candidate_bytes
    );
    for (label, sample) in [
        ("prepared", prepared_alloc),
        ("retired", retired_alloc),
        ("settled", settled_alloc),
    ] {
        eprintln!(
            "{label}: allocator-wide live usable={} active-page bytes={}",
            sample.global_allocated, sample.global_active
        );
    }
}

#[test]
fn nested_map_manifest_shrinks_while_alive_then_retires_after_owner_death() {
    assert_pinned_fixture_semantics();
    GLOBAL
        .observe_global()
        .expect("installed observing allocator");
    let _observer =
        dreamvm_term::collection_allocation_observation::observe_collection_allocations(
            record_latest_collection,
        )
        .unwrap_or_else(|_| panic!("isolated test owns its collection observer"));
    drop(run_assembled_shrink_lifetime());
    let (output, accounting) = run_assembled_shrink_lifetime();
    assert!(
        accounting.snapshot().unwrap().total > 0,
        "canonical Fragment and binary manifest survive scheduler death"
    );
    drop(output);
    let released = accounting.snapshot().unwrap();
    assert_eq!(
        released.total, 0,
        "final detached owner releases every original VM allocation: {released:?}"
    );
}
