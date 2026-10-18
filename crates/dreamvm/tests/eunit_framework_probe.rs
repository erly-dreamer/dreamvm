//! eunit framework differential probe (ct/eunit framework sweep).
//!
//! Runs the eunit test framework as OTP bytecode under DREAM and verifies the
//! observable contract matches the OTP 29.0.5 oracle. The Erlang driver
//! (`eunit_framework_driver:run/0`) is the definitive expression of the
//! surface; it self-asserts and returns `ok`, or crashes with a descriptive
//! term naming the divergent surface.
//!
//! Surfaces exercised (all verified to return `ok` on OTP 29.0.5):
//!
//! | Surface                | What is checked                                |
//! |------------------------|------------------------------------------------|
//! | `eunit:test/2` result  | all-pass generator -> `ok`; with-fail -> `error`|
//! | `?assertEqual` shape    | `{assertEqual,[..{expected,_},{value,_}..]}`   |
//! | `?assert` shape         | `{assert,[..{expected,true},{value,false}..]}` |
//! | `?assertMatch` shape    | `{assertMatch,[..{pattern,_},{value,_}..]}`    |
//! | `?assertError`/`Throw`  | `{assertException,[..{unexpected_success,_}..]}`|
//! | `{setup,...}` fixture    | setup value threads into the instantiator      |
//! | `{foreach,...}` fixture  | per-test setup/cleanup; pid/ref state          |
//!
//! The assertion-failure property lists are what CI reporters (rebar3's
//! `eunit`/`cth_readable`, mix's ExUnit-on-eunit shims) parse. A wrong tag or
//! a missing `{expected,_}`/`{value,_}` key breaks failure reporting -- a real
//! BEAM-compat divergence even when the pass/fail counts happen to match.
//!
//! ## OTP source citations
//!
//! - `lib/eunit/include/eunit.hrl`    -- `?assert*` macro expansions
//! - `lib/eunit/src/eunit.erl`        -- `test/2` -> `ok | error`
//! - `lib/eunit/src/eunit_proc.erl`   -- test-process / timeout substrate
//! - `lib/eunit/src/eunit_test.erl`   -- `run_testfun` / `mf_wrapper`
//!
//! ## Skips cleanly when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`. `mise install` provisions the
//! workspace-pinned version.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler};
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    let _module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
}

/// eunit framework probe: boots `eunit_framework_driver:run/0`, which exercises
/// generators, setup/foreach fixtures, the `eunit:test/2` ok|error contract,
/// and the `?assert*` failure-term shapes, self-asserting against the OTP
/// 29.0.5 oracle. A non-`ok` outcome crashes the driver with a descriptive
/// term that this harness surfaces.
///
/// Run with:
///
///   cargo test -p dreamvm --test eunit_framework_probe
#[test]
fn eunit_framework_driver_matches_otp_oracle() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping eunit_framework_probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    // eunit pulls in eunit_proc, eunit_test, eunit_lib, eunit_data, ... plus
    // the kernel/stdlib base. Add every OTP ebin so they load on demand.
    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    // Bring up the non-interactive `user` I/O server before booting the driver,
    // as the daemon does before dispatching `-run`/`-s`. eunit's reporter
    // (`eunit_tty`) writes its progress via `io:fwrite` to the test process's
    // group leader; without a live `user` io server the io_request never gets an
    // io_reply and the run queue drains (the B-CT-GL group-leader wedge). After
    // this bring-up `whereis(user)` is a live pid and `BootExecutor` adopts it
    // as the driver's group leader.
    let user_io_boot = BootScript {
        name: "user_io_bringup".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("dreamvm_user_io"),
            function: atom("ensure_kernel_io"),
            args: vec![],
        })],
    };
    let script = BootScript {
        name: "eunit_framework_driver".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("eunit_framework_driver"),
            function: atom("run"),
            args: vec![],
        })],
    };

    // eunit spawns test processes and uses selective receive + timeouts; use the
    // full BEAM interp stack.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("eunit-framework-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                // Match the host runtime context used by production scheduler
                // threads. Keep it entered through boot, I/O traps, and teardown.
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .expect("build eunit host runtime");
                let _runtime_context = runtime.enter();
                let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
                    .expect("qualified test VM clock");
                for ebin in &otp_ebins {
                    sched.code_path_mut().add_pathz(ebin.clone());
                }
                preload_bytes(
                    &mut sched,
                    "eunit_framework_driver",
                    dreamvm_test_fixtures::fixture_bytes("eunit_framework_driver"),
                );
                BootExecutor::new(&mut sched)
                    .run(&user_io_boot)
                    .expect("dreamvm_user_io:ensure_kernel_io must register the user io server");
                dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(&mut sched)
                    .expect("original boot owner admits its init relay");
                BootExecutor::new(&mut sched).run(&script)
            })
            .expect("spawn eunit-framework probe thread")
            .join()
            .expect("eunit-framework probe thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "eunit_framework_driver_matches_otp_oracle: probe failed.\n\
             Surfaces: eunit:test/2 ok|error / ?assert* failure shapes / \
             setup+foreach fixtures.\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace.\n\
             The driver self-asserts against the OTP 29.0.5 oracle; a crash term \
             like {{missing_assertion_key, value, _}} names the divergent surface."
        );
    }
}
