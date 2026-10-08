//! connect/4 + send + {active, once} + receive probe (httpc_handler scenario).
//!
//! Mirrors the httpc_handler side of the inets step 4 round-trip.
//!
//! ## Why this test drives the scheduler directly (not via `BootExecutor`)
//!
//! The probe round-trip is two in-VM processes exchanging data over a real
//! loopback socket: a client (`connect/4` -> `send` -> `setopts({active,
//! once})` -> `receive`) and the main process (`accept` -> `recv` -> `send` ->
//! `receive`). Both park on `receive ... after 5000`. The `{tcp, Socket, Data}`
//! delivery is asynchronous: `setopts({active, once})` arms a tokio reader task
//! that pushes the payload into the socket-delivery registry, and the scheduler
//! drains that registry into the owner's mailbox at the top of each `run_one`
//! slot (`deliver_async_io_messages`).
//!
//! Driving this fixture through `BootExecutor::run` is flaky under heavy
//! parallel load: when neither process is `TrapWaiting` (the client armed
//! active-once and is now parked on its `receive`-after) but a socket delivery
//! is still in flight, `BootExecutor`'s `Drained` handler commits to a single
//! `sleep` all the way to the nearest `receive`-after deadline -- here, the
//! fixture's 5000 ms failsafe. It does not re-drive `run_one` until that
//! deadline, so the in-flight delivery is not drained, the timer wins, and the
//! main process trips `main_timeout_waiting_for_client` at exactly ~5.0 s. That
//! coarse-sleep gap is a `dreamvm-sched` `drive_until_exit` bug (surfaced as a
//! cross-crate item); it is not a defect in this fixture or in active-once
//! delivery itself.
//!
//! This test drives the fixture on a real `Scheduler` with a poll loop that
//! re-drives `run_one` on a tight 1 ms cadence whenever the run queue drains.
//! That keeps the socket-delivery drain prompt regardless of CPU contention, so
//! the test is deterministic under load. The wait polls the actual readiness
//! condition -- the probe process exiting -- under a generous wall-clock bound,
//! rather than relying on a fixed sleep. It uses a real `.beam` fixture on a
//! real scheduler; nothing is mocked.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    let _module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
}

/// Drive `sched` until `entry` reaches a terminal state, polling the readiness
/// condition (the process exiting) rather than sleeping a fixed wall-clock span.
///
/// On `Drained` (run queue empty, the probe parked on async socket delivery)
/// this sleeps a tight 1 ms and retries so the scheduler's
/// `deliver_async_io_messages` drain runs promptly when the reader task pushes
/// the `{tcp, Socket, Data}` payload. The wall-clock bound is generous (well
/// above the fixture's own 5000 ms failsafe) so a genuine delivery failure
/// still surfaces -- as the fixture's own `{error, ...}` exit -- rather than
/// hanging the suite.
///
/// The timeout snapshot runs only after `run_one` returns and this helper still
/// owns the scheduler mutably, so no local process is executing during capture.
fn drive_to_exit(
    sched: &mut Scheduler,
    entry: &dreamvm_term::Pid,
) -> Result<dreamvm_term::OwnedTerm, String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("probe exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("probe raised: {exc:?}"));
            }
            RunResult::Drained => {
                // Run queue empty but the probe is parked on an in-flight async
                // socket delivery. Re-drive on a tight cadence so the next
                // `run_one` drains the delivery registry the moment the reader
                // task pushes the payload.
                std::thread::sleep(Duration::from_millis(1));
            }
            // Other process exited / yielded / waiting -- keep driving.
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "probe did not exit within 30s\n{}",
                Scheduler::render_process_snapshot(sched)
            ));
        }
    }
}

#[test]
fn tcp_client_active_probe() {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    // The probe's captured-function spawn uses the real erlang:spawn/1 wrapper.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    for ebin in otp.ebin_dirs().expect("pinned OTP code path") {
        sched.code_path_mut().add_pathz(ebin);
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("tcp_client_active_probe");
    preload_bytes(&mut sched, "tcp_client_active_probe", probe_bytes);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    // Initialize the genuine default-module owner before spawning the socket probe.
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

    let run_fn = sched.atom_table().intern("run").expect("atom table cap");
    let module_idx = sched
        .atom_table()
        .intern("tcp_client_active_probe")
        .expect("atom table cap");
    let module = sched
        .acquire_current_dispatch_module(&module_idx)
        .expect("tcp_client_active_probe module registered");

    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    if let Err(e) = drive_to_exit(&mut sched, &entry) {
        panic!(
            "tcp_client_active_probe failed: {e}\n\
             This indicates connect/4 + send + active-once delivery is broken.\n\
             This is the httpc_handler scenario in inets step 4."
        );
    }
}
