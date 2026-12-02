//! `VmIsolate` entry points: what a call reports when the guest halts during
//! startup or runs past its turn limit, and how export verification treats
//! modules on the code path.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::core_vm::{
    CodePath, CoreJitBackend, ExecOutcome, IsolateBootError, SlicePolicy, VmIsolate,
    VmIsolateConfig,
};
use dreamvm_nif::BeamExportMismatch;
use dreamvm_test::toolchain::OtpOraclePool;
use erly_etf::Term;

fn compile(source: &str) -> Vec<u8> {
    OtpOraclePool::global()
        .expect("pinned OTP toolchain required")
        .compile_erl(source, Duration::from_secs(15))
        .expect("erlc compile")
        .bytes
}

/// A stand-in for the kernel I/O helper whose setup halts the VM.
const HALTING_USER_IO_ERL: &str = r"
-module(dreamvm_user_io).
-export([ensure_kernel_io/0]).

ensure_kernel_io() -> erlang:halt(3).
";

/// A stand-in for the kernel I/O helper whose setup succeeds.
const READY_USER_IO_ERL: &str = r"
-module(dreamvm_user_io).
-export([ensure_kernel_io/0]).

ensure_kernel_io() -> ok.
";

/// A stand-in for the file server whose start halts the VM.
const HALTING_FILE_SERVER_ERL: &str = r"
-module(file_server).
-export([start/0]).

start() -> erlang:halt(4).
";

#[test]
fn kernel_io_startup_that_halts_reports_the_status_and_stays_unready() {
    // Loaded modules take the place of the embedded helper and OTP's file server.
    for (stand_ins, status) in [
        (vec![HALTING_USER_IO_ERL], 3),
        (vec![READY_USER_IO_ERL, HALTING_FILE_SERVER_ERL], 4),
    ] {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        for source in stand_ins {
            vm.load_bytes(&compile(source), "stand_in.beam")
                .expect("load stand-in");
        }
        let err = vm
            .ensure_kernel_io()
            .expect_err("a halt during startup is not a ready kernel");
        assert!(
            matches!(err, IsolateBootError::Halted { status: s } if s == status),
            "{err:?}"
        );
        assert!(!vm.is_kernel_io_ready());
    }
}

const SPINNER_ERL: &str = r"
-module(turn_limit_probe).
-export([spin/0, spinner/0]).

spin() ->
    register(spinner, self()),
    loop().

loop() -> loop().

spinner() -> whereis(spinner).
";

#[test]
fn threaded_call_past_its_turn_limit_stops_and_reaps_the_call() {
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 2,
        multi_threaded: true,
        max_turns: 200,
        ..VmIsolateConfig::default()
    });
    vm.load_bytes(&compile(SPINNER_ERL), "turn_limit_probe.beam")
        .expect("load probe");

    let started = Instant::now();
    let err = vm
        .run_scheduled_etf("turn_limit_probe", "spin", &[])
        .expect_err("an endless call exceeds its turn limit");
    assert!(
        matches!(
            &err,
            IsolateBootError::TurnLimitExceeded { max_turns: 200, mfa }
                if mfa == "turn_limit_probe:spin/0"
        ),
        "{err:?}"
    );
    // 200 turns of about 4,000 reductions each take milliseconds, not a
    // wall-clock fallback.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "turn limit took {:?}",
        started.elapsed()
    );

    // The abandoned call no longer runs: its registered name is gone.
    assert_eq!(
        vm.run_scheduled_etf("turn_limit_probe", "spinner", &[])
            .expect("query spinner"),
        ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("undefined")))
    );
}

const EXPORT_PROBE_ERL: &str = r"
-module(export_probe).
-export([f/0]).

f() -> ok.
";

#[test]
fn export_verification_reads_code_path_modules_without_loading_them() {
    let dir = tempfile::tempdir().expect("temp code dir");
    let probe = compile(EXPORT_PROBE_ERL);
    std::fs::write(dir.path().join("export_probe.beam"), &probe).expect("write export_probe.beam");
    // The same module under another file name, and a file that is not BEAM code.
    std::fs::write(dir.path().join("other.beam"), &probe).expect("write other.beam");
    std::fs::write(dir.path().join("unparsable.beam"), b"not a beam file")
        .expect("write unparsable.beam");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(vec![dir.path().to_path_buf()]));

    vm.verify_beam_module_exports([("export_probe", "f", 0)])
        .expect("export_probe:f/0 is on the code path");
    let err = vm
        .verify_beam_module_exports([
            ("export_probe", "f", 1),
            ("other", "f", 0),
            ("unparsable", "f", 0),
            ("absent", "f", 0),
        ])
        .expect_err("each of these declarations fails");
    let [arity, other, unparsable, absent] = err.mismatches.as_slice() else {
        panic!("one mismatch per declaration: {:?}", err.mismatches);
    };
    assert_eq!(
        arity,
        &BeamExportMismatch::ArityMismatch {
            module: "export_probe".to_owned(),
            function: "f".to_owned(),
            expected_arity: 1,
            available_arities: vec![0],
        }
    );
    let invalid_at = |mismatch: &BeamExportMismatch, file: &str| match mismatch {
        BeamExportMismatch::InvalidModule { path, detail, .. } => {
            assert!(path.ends_with(file), "{path}");
            detail.clone()
        }
        other => panic!("expected an invalid module, got {other:?}"),
    };
    let detail = invalid_at(other, "other.beam");
    assert!(detail.contains("defines module `export_probe`"), "{detail}");
    invalid_at(unparsable, "unparsable.beam");
    assert_eq!(
        absent,
        &BeamExportMismatch::MissingModule {
            module: "absent".to_owned(),
            function: "f".to_owned(),
            arity: 0,
        }
    );
    // Verification reads the module's exports; it does not install it.
    for name in ["export_probe", "other"] {
        let module = vm.atoms().intern(name);
        assert!(vm.code_server().active_id_of(module).is_none(), "{name}");
    }
}

const QUICK_ERL: &str = r"
-module(quick_probe).
-export([ok/0, count/1, mark/0, marked/0]).

ok() -> ok.

count(0) -> done;
count(N) -> count(N - 1).

mark() -> persistent_term:put(quick_probe_marked, true).

marked() -> persistent_term:get(quick_probe_marked, false).
";

#[test]
fn a_call_with_no_turns_is_refused_on_every_scheduler_backend() {
    for (schedulers, multi_threaded) in [(1, false), (2, true)] {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers,
            multi_threaded,
            max_turns: 0,
            ..VmIsolateConfig::default()
        });
        vm.load_bytes(&compile(QUICK_ERL), "quick_probe.beam")
            .expect("load probe");
        let result = vm.run_scheduled_etf("quick_probe", "ok", &[]);
        assert!(
            matches!(
                &result,
                Err(IsolateBootError::TurnLimitExceeded { max_turns: 0, .. })
            ),
            "schedulers={schedulers}: {result:?}"
        );
    }
}

#[test]
fn a_threaded_call_that_finishes_past_its_turn_limit_is_refused() {
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 2,
        multi_threaded: true,
        max_turns: 2,
        slice_policy: SlicePolicy::Preemptive(NonZeroU32::new(100).unwrap()),
        ..VmIsolateConfig::default()
    });
    vm.load_bytes(&compile(QUICK_ERL), "quick_probe.beam")
        .expect("load probe");
    // Tens of thousands of reductions take far more than two 100-reduction
    // turns, however quickly the schedulers finish them.
    let result = vm.run_scheduled_etf("quick_probe", "count", &[Term::Integer(20_000)]);
    assert!(
        matches!(
            &result,
            Err(IsolateBootError::TurnLimitExceeded { max_turns: 2, .. })
        ),
        "{result:?}"
    );
}

/// Fails its first drive without running anything, then drives normally.
struct FailOnceBackend {
    failed: bool,
}

impl CoreJitBackend for FailOnceBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        if !self.failed {
            self.failed = true;
            return Err("injected backend failure".to_owned());
        }
        Ok(cluster.run_until_quiescent(reduction_budget, max_turns))
    }
}

#[test]
fn a_call_whose_drive_fails_never_runs_later() {
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        ..VmIsolateConfig::default()
    });
    vm.load_bytes(&compile(QUICK_ERL), "quick_probe.beam")
        .expect("load probe");
    vm.set_jit_backend(Some(Box::new(FailOnceBackend { failed: false })));

    let err = vm
        .run_scheduled_etf("quick_probe", "mark", &[])
        .expect_err("the first drive fails");
    assert!(matches!(&err, IsolateBootError::Jit(_)), "{err:?}");
    // The next drive runs only its own call: the failed one was withdrawn.
    assert_eq!(
        vm.run_scheduled_etf("quick_probe", "marked", &[])
            .expect("second call"),
        ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("false")))
    );
}

const HOST_VALUE_ERL: &str = r"
-module(host_value_probe).
-export([id/1, middle/1, die/0, magic_ref/0]).

id(X) -> X.

%% The whole bytes of `B` that start four bits in.
middle(B) ->
    <<_:4, M:(byte_size(B) - 1)/binary, _:4>> = B,
    M.

%% A magic reference, with its external term format. This is the call
%% `atomics:new(1, [])` makes; the bare isolate has no `atomics` module.
magic_ref() ->
    R = erts_internal:atomics_new(1, 1),
    {R, term_to_binary(R)}.

%% Another process's exit signal ends the call; it raises nothing itself.
die() ->
    Self = self(),
    spawn(fun() -> exit(Self, boom) end),
    receive after infinity -> ok end.
";

fn host_value_vm() -> VmIsolate {
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        ..VmIsolateConfig::default()
    });
    vm.load_bytes(&compile(HOST_VALUE_ERL), "host_value_probe.beam")
        .expect("load probe");
    vm
}

#[test]
fn a_binary_starting_mid_byte_returns_as_its_whole_bytes() {
    let mut vm = host_value_vm();
    let input: Vec<u8> = (0..100u8).map(|i| i.wrapping_mul(37)).collect();
    let expected: Vec<u8> = input
        .windows(2)
        .map(|w| (w[0] << 4) | (w[1] >> 4))
        .collect();
    assert_eq!(
        vm.run_scheduled_etf("host_value_probe", "middle", &[Term::Binary(input)])
            .expect("call"),
        ExecOutcome::Value(Term::Binary(expected))
    );
}

#[test]
fn a_native_record_round_trips_with_its_fields() {
    let mut vm = host_value_vm();
    let record = Term::native_record(erly_etf::NativeRecord {
        module: erly_symbols::Atom::known("host_value_probe"),
        name: erly_symbols::Atom::known("point"),
        is_exported: true,
        fields: vec![
            (erly_symbols::Atom::known("x"), Term::SmallInteger(1)),
            (erly_symbols::Atom::known("y"), Term::SmallInteger(2)),
        ],
    });
    assert_eq!(
        vm.run_scheduled_etf("host_value_probe", "id", std::slice::from_ref(&record))
            .expect("call"),
        ExecOutcome::Value(record)
    );
}

#[test]
fn a_magic_reference_returns_as_the_reference_its_external_form_names() {
    let mut vm = host_value_vm();
    let outcome = vm
        .run_scheduled_etf("host_value_probe", "magic_ref", &[])
        .expect("call");
    let ExecOutcome::Value(Term::Tuple(pair)) = &outcome else {
        panic!("expected {{Ref, Binary}}, got {outcome:?}");
    };
    let [returned, Term::Binary(encoded)] = pair.as_slice() else {
        panic!("expected {{Ref, Binary}}, got {pair:?}");
    };
    let decoded = erly_etf::decode_with_prefix(encoded).expect("term_to_binary output decodes");
    assert!(matches!(returned, Term::Reference(_)), "{returned:?}");
    assert_eq!(returned, &decoded);
}

#[test]
fn a_call_ended_by_an_exit_signal_reports_the_exit_class() {
    let mut vm = host_value_vm();
    assert_eq!(
        vm.run_scheduled_etf("host_value_probe", "die", &[])
            .expect("call"),
        ExecOutcome::Exception {
            class: "exit".to_owned(),
            reason: Term::Atom(erly_symbols::Atom::known("boom")),
        }
    );
}

#[test]
fn a_sandboxed_call_ended_by_an_exit_signal_reports_the_exit_class() {
    use dreamvm_host_runtime::script_sandbox::{SandboxSurface, ScriptEvalError, ScriptSandbox};

    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::SupervisedActors)
        .with_beam_module(compile(HOST_VALUE_ERL))
        .build()
        .expect("sandbox builds");
    match sandbox.eval_call_raw("host_value_probe", "die", &[], 1_000_000) {
        Err(ScriptEvalError::Exception { class, reason }) => {
            assert_eq!(class, "exit", "{reason:?}");
            assert_eq!(reason.as_atom(), Some(erly_symbols::Atom::known("boom")));
        }
        other => panic!("expected an exit, got {other:?}"),
    }
}
