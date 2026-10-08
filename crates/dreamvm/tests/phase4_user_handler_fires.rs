//! Proves that user-installed OTP logger handlers fire on a log call.
//!
//! The test boots `:logger` (the same setup as Phase 4) and then calls
//! `logger:log(info, <<"probe: user handler fires">>)` via the OTP logger API.
//! The call routes through `logger.beam`'s `do_log` -> `logger_backend` ->
//! each registered handler's `log/2`. DREAM's `dreamvm_log_handler` is one of
//! those handlers; its `log/2` calls `dreamvm_internal:emit_log_event/1` which
//! pushes to `backend::ring`. The assertion: the event reaches the ring buffer.
//!
//! The test skips when the `mise.toml`-pinned OTP or Elixir installation is
//! absent.

mod support;

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_symbols::Atom;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn elixir_root() -> Option<PathBuf> {
    support::elixir_root(file!())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

fn collect_elixir_ebin_dirs(elixir_root: &Path) -> Vec<PathBuf> {
    support::elixir_ebin_dirs(elixir_root)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// User-installed handlers fire through `logger.beam`'s handler chain.
///
/// Boots `:logger` (same preamble as `phase4_elixir_boot.rs`), then calls
/// `logger:log(info, <<"probe: user handler fires">>)` and asserts the event
/// reaches DREAM's ring buffer via `dreamvm_log_handler:log/2`.
///
#[test]
fn phase4_user_handler_fires_on_log_call() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let mut ebins = collect_otp_ebin_dirs(&otp_root);
    ebins.extend(collect_elixir_ebin_dirs(&elixir_root));
    assert!(!ebins.is_empty(), "expected ebin dirs from OTP + Elixir");

    // Chain A #36 keystone: run the boot driver on a scoped thread with
    // BEAM_INTERP_STACK_SIZE; the real-AC boot path recurses deeper through
    // apply_fun + Inspect.Algebra than the retired Rust-AC intercept.
    let (outcome, before_count, after_count) = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("phase4-user-handler-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
                    .expect("qualified test VM clock");
                let logging = sched.logging_backend();
                for ebin in &ebins {
                    sched.code_path_mut().add_pathz(ebin.clone());
                }
                let atoms = sched.arc_atom_table();
                let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
                    .expect("kernel.app must be on the code path for phase4 user-handler probe");
                let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
                    .expect("pack the validated kernel application descriptor");
                let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
                    name: atom("application_controller"),
                    module: atom("application_controller"),
                    function: atom("start"),
                    args: vec![packed_kernel],
                })];
                instructions.extend(dreamvm_logging::make_logger_preamble(true));
                instructions.extend([
                    BootInstruction::Apply(ApplyEntry {
                        module: atom("application"),
                        function: atom("ensure_all_started"),
                        args: vec![erly_etf::Term::Atom(atom("kernel"))],
                    }),
                    BootInstruction::Apply(ApplyEntry {
                        module: atom("logger"),
                        function: atom("log"),
                        args: vec![
                            erly_etf::Term::Atom(atom("error")),
                            erly_etf::Term::Binary(
                                b"probe: user handler fires via dreamvm_log_handler".to_vec(),
                            ),
                        ],
                    }),
                ]);
                let script = BootScript {
                    name: "phase4_user_handler_fires".into(),
                    version: "1.0".into(),
                    instructions,
                };
                let count_events = || {
                    logging
                        .recent_events()
                        .iter()
                        .filter(|event| event.message.contains("probe: user handler fires"))
                        .count()
                };
                let before_count = count_events();
                let outcome = BootExecutor::new(&mut sched).run(&script);
                let after_count = count_events();
                (outcome, before_count, after_count)
            })
            .expect("spawn phase4 user-handler boot driver thread")
            .join()
            .expect("phase4 user-handler boot driver thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "phase4_user_handler_fires: boot/log call crashed \
             (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}"
        );
    }

    assert!(
        after_count > before_count,
        "phase4_user_handler_fires: logger:log/2 call did not produce an event in the \
         ring buffer. The handler chain did not fire through dreamvm_log_handler:log/2. \
         before={before_count} after={after_count}. Run with \
         DREAMVM_TRACE_DISPATCH=1 to inspect the dispatch trace."
    );
}
