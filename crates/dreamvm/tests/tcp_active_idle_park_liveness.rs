//! Active-mode socket delivery liveness when the owner genuinely parks idle.
//!
//! ## The seam under test
//!
//! A sibling lane fixed the TLS *acceptor* liveness bug (scheduler idle parks
//! now wake on async-trap completion). It left a DISTINCT, related seam filed
//! in `docs/process/backlog.md`: the active-mode socket *reader* path. The
//! hypothesis: when a socket is `{active, once}`/`{active, true}` and the owner
//! is blocked in `receive` while the scheduler has parked idle, incoming data
//! might not re-schedule the owner promptly, a liveness gap mirroring the
//! acceptor bug.
//!
//! ## What this proves
//!
//! The active-mode reader-waker seam is wired and DOES wake an idle-parked
//! owner: the reader task pokes the per-VM `SocketDeliveryWaker` on every push
//! (`dreamvm_bif_inet::resource::spawn_socket_reader`,
//! native socket reader), and the scheduler's
//! idle parks (`do_park_for_io` / `do_park_until_next_timer`) select on
//! `socket_delivery_notify` whenever an active-mode registration exists
//! (`registration_count() > 0`). Unlike the acceptor case, a *passive*
//! acceptor owns no registration, so the park had no socket gate and slept to
//! the timer deadline, an active-mode socket is registered by construction the
//! moment `{active, _}` is armed, so the park always listens for its delivery.
//!
//! This drives the REAL [`Scheduler::run_entry`] loop (NOT `BootExecutor`,
//! whose `has_trap_waiting` 1 ms re-poll masks idle-park latency), which is the
//! exact idle path that exposed the acceptor bug. The fixture's peer delays
//! ~800 ms after the owner arms active-once before sending, so the owner, armed
//! `{active, once}`, blocked in a
//! 4000 ms `receive`, with no other runnable work, genuinely parks idle. A
//! liveness gap would stall delivery until the 4000 ms `after` fired and the
//! fixture would return `error(active_once_idle_timeout)`. A wedge (no delivery
//! at all) is turned into a failure by the outer wall-clock cap.
//!
//! ## OTP differential (ADR 0008)
//!
//! Verified against OTP 29.0.5 (`active_idle_diff`): the equivalent program
//! delivers `{tcp, S, <<"late">>}` at ~800 ms (tracking the peer's send), never
//! waiting out the 4000 ms `after`, VERDICT `{delivered, ~800}`. DREAM must
//! match: the fixture returns monotonic milliseconds around its active receive.
//! Cold socket setup and close remain in the separately reported whole-run
//! time;
//! the independent 20 s cap still bounds the complete test execution.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
use dreamvm_sched::{EntryPoint, Scheduler, SpawnOpts};

fn lower_module(_sched: &Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"))
}

/// An idle-parked owner of an `{active, once}` socket must be re-scheduled
/// promptly when the peer sends, not wait out its receive timeout.
///
/// Bounded by an outer wall-clock cap on a dedicated scheduler thread: a
/// regression that fails to wake the idle park would stall the owner until its
/// 4000 ms `after`, and a true wedge would never return, so the cap turns
/// either into a test failure instead of a hung suite.
#[test]
fn active_once_idle_owner_wakes_on_late_send() {
    let (tx, rx) = std::sync::mpsc::channel::<Result<(Duration, i64), String>>();

    let handle = std::thread::spawn(move || {
        let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
            .expect("qualified test VM clock");
        // Socket calls and captured-function spawn use their genuine OTP
        // wrappers.
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP must be installed");
        for ebin in otp.ebin_dirs().expect("pinned OTP code path") {
            sched.code_path_mut().add_pathz(ebin);
        }
        let module = lower_module(
            &sched,
            "tcp_active_idle_park_liveness",
            dreamvm_test_fixtures::fixture_bytes("tcp_active_idle_park_liveness"),
        );
        let module = sched
            .activate_portable_module(Arc::new(module))
            .expect("portable test module activates");

        // gen_tcp:listen/connect/accept/send spawn async trap tasks via
        // Handle::try_current() inside the BIF body; an entered multi-thread
        // runtime drives them and the active-mode reader task.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let _guard = runtime.handle().enter();

        // Initialize the genuine default-module owner before spawning the
        // socket probe.
        // inet_config requires the genuine application environment owner.
        let atoms = sched.arc_atom_table();
        let kernel_keys = dreamvm_sched::kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
            .expect("kernel.app on the genuine OTP code path");
        let packed_kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
            .expect("pack the original kernel application descriptor");
        dreamvm_sched::BootExecutor::new(&mut sched)
            .run(&dreamvm_code_server::BootScript {
                name: "inet-db-startup".into(),
                version: "1.0".into(),
                instructions: vec![
                    dreamvm_code_server::BootInstruction::KernelProcess(
                        dreamvm_code_server::KernelProcessEntry {
                            name: erly_symbols::Atom::from_utf8(b"application_controller")
                                .expect("AC atom"),
                            module: erly_symbols::Atom::from_utf8(b"application_controller")
                                .expect("AC atom"),
                            function: erly_symbols::Atom::from_utf8(b"start").expect("start atom"),
                            args: vec![packed_kernel],
                        },
                    ),
                    dreamvm_code_server::BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
                        module: erly_symbols::Atom::from_utf8(b"inet_db").expect("module atom"),
                        function: erly_symbols::Atom::from_utf8(b"start").expect("function atom"),
                        args: vec![],
                    }),
                ],
            })
            .expect("inet_db initializes the original TCP defaults");

        let run_fn = sched.atom_table().intern("run").expect("intern run");
        let entry = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: run_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let started = Instant::now();
        let result = match sched.run_entry(&entry) {
            Ok(value) => value
                .as_portable_small()
                .map(|receive_ms| (started.elapsed(), receive_ms))
                .ok_or_else(|| {
                    "fixture must return active-receive milliseconds as a small integer".to_owned()
                }),
            Err(e) => Err(format!("{e:?}")),
        };
        let _ = tx.send(result);
    });

    // The fixture's internal receives are bounded (4000 ms active-once wait,
    // ~800 ms peer delay). Cold socket setup is measured separately from the
    // active receive and can dominate total execution. Cap the whole thing
    // at 20 s so a regression that idles-until-timer (or wedges) surfaces as a
    // failure rather than hanging the suite.
    let deadline = Instant::now() + Duration::from_secs(20);
    let outcome = loop {
        match rx.try_recv() {
            Ok(r) => break Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
        }
    };

    match outcome {
        Some(Ok((whole_elapsed, receive_ms))) => {
            eprintln!("TCP active receive: {receive_ms} ms; whole run: {whole_elapsed:?}");
            let _ = handle.join();
            // Timing band proves the seam, not just a return code:
            //  - lower bound (>= 700 ms, the ~800 ms peer delay minus slack):
            //    the owner genuinely PARKED and waited for the real delayed
            //    send; an instant return would mean the data was already
            //    queued (a hot run queue), not an idle-park wake.
            //  - upper bound (< 4000 ms `after`): the wake was prompt; a
            //    liveness gap would stall until the receive timeout fired.
            assert!(
                receive_ms >= 700,
                "active receive completed in {receive_ms} ms (< 700 ms); \
                 whole run {whole_elapsed:?}: the owner did not park \
                 and wait for the real delayed send, the idle window was not \
                 exercised, so this run does not prove the wakeup seam"
            );
            assert!(
                receive_ms < 3500,
                "active receive completed in {receive_ms} ms (>= 3500 ms); \
                 whole run {whole_elapsed:?}: delivery stalled \
                 toward the 4000 ms receive timeout, the idle-parked owner was \
                 not woken promptly by the late send (the liveness gap)"
            );
        }
        Some(Err(e)) => {
            let _ = handle.join();
            panic!(
                "active-mode idle-park delivery diverged: {e}\n\
                 The owner armed {{active, once}} and parked idle; the peer's \
                 late send must wake it within its receive window. OTP 29.0.5 \
                 delivers {{tcp, S, <<\"late\">>}} at ~800 ms (VERDICT \
                 {{delivered, ~800}}), never waiting out the 4000 ms after."
            );
        }
        None => {
            // Do not join: the scheduler thread may be wedged idling with the
            // delivery never woken; joining would hang the test process.
            panic!(
                "active-mode idle-park delivery wedged (no result within the \
                 wall-clock cap). A reader push that failed to poke \
                 socket_delivery_notify, or an idle park that did not listen \
                 for it, would leave the parked owner un-rescheduled."
            );
        }
    }
}
