#![cfg(feature = "beam")]

//! Live wiring for TRUE `busy_dist_port` process-suspend / resume (#157).
//!
//! The behavioral half of `busy_dist_port` back-pressure that the
//! `busy_dist_port_monitor` tests do NOT cover: where those prove the
//! `system_monitor` observability hook (`BusyDistPort` -> `{monitor, SusPid,
//! busy_dist_port, DistPort}`), these prove that a sender which drove a peer's
//! outbound queue over `+zdbbl` under the ACCUMULATING producer, where the
//! queue STAYS busy across sends, is TRULY suspended off the run queue
//! (`DistEvent::SuspendDistSender` -> owner-local Store park), and that every
//! sender parked on a port resumes at once when it drains
//! (`DistEvent::ResumeDistSenders` -> owner-local Store resume).
//!
//! These drive the scheduler's `apply_dist_events` directly (a real 2-node
//! slow-peer link is headless-hard and timing-fragile); the accumulating
//! queue/watermark model that PRODUCES these events is proven deterministically
//! in `dreamvm_distribution::dist_out_queue`'s `accumulating_*` unit tests, and
//! the node-drain leg (`DreamNode::drain_busy_dist_suspends` /
//! `drain_busy_dist_resumes`) is proven in `dreamvm-node`. Together they cover
//! the full path: accumulating send -> busy edge that stays busy -> recorded
//! park -> `SuspendDistSender` -> real process suspend; slow peer drains ->
//! recorded resume -> `ResumeDistSenders` -> real process resume.
//!
//! OTP: `erts/emulator/beam/dist.c:3746` (`erts_suspend` of the sender on the
//! busy up-crossing) and `:4718-4720` (`erts_resume_processes(
//! get_suspended_on_de(dep))` on the down-crossing below `+zdbbl / 2`).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;

use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};

use dreamvm_bif_traits::BifVisibility;
use dreamvm_ir::lower;

use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};

use dreamvm_term::BifResolver;
use dreamvm_term::{Pid as DreamPid, Port as DreamPort};

use erly_symbols::Atom;

fn fixture_bif_table() -> BifTable {
    let mut table = BifTable::new();

    {
        fn unexpected_fixture_bif<'call>(
            call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            call.raise(ExceptionSpec::Badarg)
                .expect("the fixture-only selected terminal installs")
        }

        table.extend_process_bif_resolver();
        let missing = dreamvm_bif_erlang::CANONICAL_BIFS
            .iter()
            .copied()
            .filter(|&(module, function, arity)| {
                table
                    .resolve_bif(&Atom::known(module), &Atom::known(function), arity)
                    .is_none()
            })
            .map(|(module, function, arity)| BifRegistration {
                module,
                function,
                arity,
                cost_model: BifCostModel::Constant(1),
                func: unexpected_fixture_bif,
                cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
                capability: None,
                visibility: BifVisibility::Public,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: module_path!(),
            })
            .collect::<Vec<_>>();
        table.extend_entries(missing);
    }
    table
}

fn make_scheduler_with_async_sender() -> (
    Scheduler,
    DreamPid,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let table = fixture_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &table).expect("lower async_dist fixture");
    let mut sched = Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate async_dist fixture");
    let sender = sched.spawn_activated_module(
        Arc::clone(&owner),
        EntryPoint {
            function: sched
                .atom_table()
                .intern("async_dist_consumer")
                .expect("intern async_dist entry"),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let mut reached_service_boundary = false;
    for _ in 0..1_000 {
        match sched.run_one() {
            RunResult::Waiting(pid) if pid == sender => {
                reached_service_boundary = true;
                break;
            }
            RunResult::Exception(pid, error) if pid == sender => {
                panic!("the real async_dist caller raised before flag commitment: {error:?}")
            }
            RunResult::Exited(pid, reason, value) if pid == sender => {
                panic!(
                    "the real async_dist caller exited before flag commitment: {reason:?} {value:?}"
                )
            }
            _ => {}
        }
    }
    assert!(
        reached_service_boundary,
        "the real BEAM caller reaches its post-process_flag service boundary",
    );
    (sched, sender, owner)
}

fn dist_port(sched: &Scheduler, id: u64) -> DreamPort {
    sched
        .vm_identity_domain()
        .mint_port(id)
        .expect("valid local distribution port")
}

fn status(sched: &Scheduler, pid: &DreamPid) -> ProcessStatus {
    sched
        .test_with_resident(pid, |process| process.status.clone())
        .unwrap_or_else(|| panic!("process remains resident: {pid:?}"))
}

/// `async_dist` MECHANISM: a sender with `process_flag(async_dist, true)` is NOT
/// suspended by a busy-dist-port up-crossing. OTP's `ctx->ignore_busy` opt-out
/// (`dist.c:3273`) skips the suspend at `dist.c:3685`, so the send buffers
/// without ever parking the caller. The paired non-`async_dist` sender, driven by
/// the SAME event, IS parked, proving the flag is what makes the difference.
///
/// This is the tractable half of `async_dist`: driving `apply_dist_events`
/// directly proves the flag gates the suspend at
/// the scheduler's `SuspendDistSender` owner operation. A full hermetic
/// differential would need a genuinely saturated 2-node link (a slow real peer
/// holding the outbound queue over `+zdbbl` while a fast sender floods it),
/// which is headless-hard and timing-fragile. This is the same reason the base
/// `SuspendDistSender` behavior is proven here rather than over a live link.
#[test]
fn async_dist_sender_is_not_suspended_by_busy_dist_port() {
    let (mut sched, async_sender, owner) = make_scheduler_with_async_sender();
    let plain_sender = sched.spawn_activated_module(
        owner,
        EntryPoint {
            function: sched
                .atom_table()
                .intern("async_dist_plain")
                .expect("intern plain busy-dist sender"),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let port = dist_port(&sched, 11);

    assert_eq!(
        sched.test_with_resident(&async_sender, |process| process.flags.async_dist),
        Some(true),
        "the caller's real process_flag/2 invocation owns the async policy",
    );

    // Same busy up-crossing drives BOTH senders' park.
    let dist = sched.dist_inbox_sender();
    dist.push(DistEvent::SuspendDistSender {
        sus_pid: async_sender.clone(),
        dist_port: port.clone(),
    });
    dist.push(DistEvent::SuspendDistSender {
        sus_pid: plain_sender.clone(),
        dist_port: port.clone(),
    });
    for _ in 0..4 {
        let _ = sched.run_one();
    }

    assert_ne!(
        status(&sched, &async_sender),
        ProcessStatus::Suspended,
        "an async_dist sender must never be parked on a busy dist port"
    );
    assert_eq!(
        status(&sched, &plain_sender),
        ProcessStatus::Suspended,
        "the paired plain sender IS parked because the flag is the only difference"
    );
}
