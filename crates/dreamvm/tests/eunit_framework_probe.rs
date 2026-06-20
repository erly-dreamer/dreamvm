//! eunit framework differential probe (ct/eunit framework sweep).
//!
//! Runs the eunit test framework as OTP bytecode under DREAM and verifies the
//! observable contract matches the OTP 29.0.1 oracle. The Erlang driver
//! (`eunit_framework_driver:run/0`) is the definitive expression of the
//! surface; it self-asserts and returns `ok`, or crashes with a descriptive
//! term naming the divergent surface.
//!
//! Surfaces exercised (all verified to return `ok` on OTP 29.0.1):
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
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI has it; local agents that have
//! not run `mise install` get a skip notice instead of a failure.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler};
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module));
}

/// eunit framework probe: boots `eunit_framework_driver:run/0`, which exercises
/// generators, setup/foreach fixtures, the `eunit:test/2` ok|error contract,
/// and the `?assert*` failure-term shapes, self-asserting against the OTP
/// 29.0.1 oracle. A non-`ok` outcome crashes the driver with a descriptive
/// term that this harness surfaces.
///
/// Run with:
///
///   cargo test -p dreamvm --test eunit_framework_probe
#[test]
fn eunit_framework_driver_matches_otp_oracle() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping eunit_framework_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    // eunit pulls in eunit_proc, eunit_test, eunit_lib, eunit_data, ... plus
    // the kernel/stdlib base. Add every OTP ebin so they load on demand.
    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let driver_bytes = dreamvm_test_fixtures::fixture_bytes("eunit_framework_driver");
    preload_bytes(&mut sched, "eunit_framework_driver", driver_bytes);

    // Bring up the headless `user` io server BEFORE booting the driver, exactly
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
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("eunit-user-io-bringup".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&user_io_boot))
            .expect("spawn user-io bring-up thread")
            .join()
            .expect("user-io bring-up thread panicked")
    })
    .expect("dreamvm_user_io:ensure_kernel_io must register the user io server");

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
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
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
             The driver self-asserts against the OTP 29.0.1 oracle; a crash term \
             like {{missing_assertion_key, value, _}} names the divergent surface."
        );
    }
}
