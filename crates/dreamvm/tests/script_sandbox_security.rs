//! End-to-end adversarial security, quota, resource-bomb, and churn suite for [`ScriptSandbox`].
//!
//! Compiles real `.beam` modules via the pinned OTP toolchain (`OtpOraclePool`) with zero mocks.

#![cfg(feature = "beam-core")]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dreamvm::codec::{Bytes, OwnedTerm};
use dreamvm::prelude::{Atom, Pid};
use dreamvm::sandbox::{
    AllowedModules, ClockEntropyProvider, ExhaustionPolicy, IsolateMemoryQuota,
    PrevalidatedBootImage, SandboxSurface, ScriptEvalError, ScriptSandbox, ScriptSandboxError,
    VmIsolate,
};
use dreamvm_host_runtime::VmIsolate as CoreVmIsolate;
use dreamvm_test::toolchain::OtpOraclePool;

const SEC_PROBE_ERL: &str = r#"
-module(sec_probe).
-export([
    pure_compute/2,
    map_roundtrip/1,
    bin_roundtrip/1,
    call_self/0,
    call_node/0,
    call_spawn/0,
    call_send_self/0,
    call_ets_new/0,
    call_os_cmd/0,
    call_file_read/0,
    call_put/0,
    call_system_info_schedulers/0,
    call_apply_os_cmd/0,
    call_fun_self/0,
    spin_forever/1,
    binary_bomb/1,
    map_bomb/1,
    atom_bomb/2,
    decode_unseen_atom_term/1,
    raise_rule_error/1,
    raise_shared/1,
    watch_raise_shared/1,
    allowed_helper/1,
    re_pure_match/0,
    re_scan_pathological/0,
    re_kill_yielding/0
]).

pure_compute(N, List) when is_integer(N), N >= 0, is_list(List) ->
    Mapped = map_double_plus_one(List),
    Sum = sum_list(Mapped, 0),
    Fib = fib_loop(N, 0, 1),
    {ok, Fib, Sum, lists:reverse(Mapped)}.

map_double_plus_one([]) ->
    [];
map_double_plus_one([H | T]) ->
    [H * 2 + 1 | map_double_plus_one(T)].

sum_list([], Acc) ->
    Acc;
sum_list([H | T], Acc) ->
    sum_list(T, Acc + H).

fib_loop(0, A, _B) ->
    A;
fib_loop(N, A, B) ->
    fib_loop(N - 1, B, A + B).

map_roundtrip(M) when is_map(M) ->
    Keys = maps:keys(M),
    maps:put(<<"count">>, length(Keys), M).

bin_roundtrip(Bin) when is_binary(Bin) ->
    Parts = binary:split(Bin, <<",">>, [global]),
    {length(Parts), iolist_to_binary(lists:reverse(Parts))}.

call_self() ->
    erlang:self().

call_node() ->
    erlang:node().

call_spawn() ->
    erlang:spawn(fun() -> ok end).

call_send_self() ->
    Pid = erlang:self(),
    Pid ! hi.

call_ets_new() ->
    ets:new(tab, [set]).

call_os_cmd() ->
    os:cmd("id").

call_file_read() ->
    file:read_file("/etc/passwd").

call_put() ->
    erlang:put(k, v).

call_system_info_schedulers() ->
    erlang:system_info(schedulers).

call_apply_os_cmd() ->
    erlang:apply(os, cmd, ["id"]).

call_fun_self() ->
    F = fun erlang:self/0,
    F().

spin_forever(N) ->
    spin_forever(N + 1).

binary_bomb(Bytes) when is_integer(Bytes), Bytes > 0 ->
    binary:copy(<<7>>, Bytes).

map_bomb(N) ->
    map_bomb_loop(N, #{}).

map_bomb_loop(0, Acc) ->
    map_size(Acc);
map_bomb_loop(N, Acc) ->
    Key = binary:copy(<<65>>, 512),
    map_bomb_loop(N - 1, maps:put({N, Key}, N, Acc)).

atom_bomb(Prefix, Count) ->
    atom_bomb_loop(Prefix, Count, 0).

atom_bomb_loop(_Prefix, 0, Acc) ->
    Acc;
atom_bomb_loop(Prefix, Left, Acc) ->
    Bin = iolist_to_binary([Prefix, integer_to_binary(Left)]),
    _ = binary_to_atom(Bin, utf8),
    atom_bomb_loop(Prefix, Left - 1, Acc + 1).

decode_unseen_atom_term(Etf) when is_binary(Etf) ->
    binary_to_term(Etf).

raise_shared(N) ->
    erlang:error(shared(N, leaf)).

watch_raise_shared(N) ->
    {Pid, Ref} = spawn_monitor(fun() -> raise_shared(N) end),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    end.

shared(0, T) ->
    T;
shared(N, T) ->
    shared(N - 1, {T, T}).

raise_rule_error(X) ->
    erlang:error({bad_rule, X, [<<"tier">>, 1.5]}).

allowed_helper(X) ->
    X + 10.

re_pure_match() ->
    re:run(<<"hello 42">>, <<"\\w+\\s+(\\d+)">>).

re_scan_pathological() ->
    Subj = binary:copy(<<"a">>, 200000),
    re:run(Subj, <<"\\w+\\d">>).

re_kill_yielding() ->
    Subj = binary:copy(<<"a">>, 200000),
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        Self ! started,
        re:run(Subj, <<"\\w+\\d">>)
    end),
    receive started -> ok end,
    erlang:yield(),
    erlang:exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    end.
"#;

const EXTRA_HELPER_ERL: &str = r#"
-module(extra_helper).
-export([triple/1]).

triple(X) ->
    X * 3.
"#;

fn compile_beam(source: &str) -> Vec<u8> {
    let pool = OtpOraclePool::global().expect("discover pinned OTP toolchain");
    pool.compile_erl(source, Duration::from_secs(15))
        .expect("compile real .beam fixture")
        .bytes
}

fn sec_probe_beam() -> &'static [u8] {
    static BEAM: OnceLock<Vec<u8>> = OnceLock::new();
    BEAM.get_or_init(|| compile_beam(SEC_PROBE_ERL)).as_slice()
}

fn extra_helper_beam() -> &'static [u8] {
    static BEAM: OnceLock<Vec<u8>> = OnceLock::new();
    BEAM.get_or_init(|| compile_beam(EXTRA_HELPER_ERL))
        .as_slice()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let local_offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;

        // Local file header
        out.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u32.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}

fn assert_blocked_exception(err: Result<OwnedTerm, ScriptEvalError>, label: &str) {
    match err {
        Err(ScriptEvalError::Exception { class, reason }) => {
            assert_eq!(class, "error", "{label}: expected error class, got {class}");
            let atom = reason
                .as_atom()
                .expect("blocked BIF exception reason should be an atom");
            assert_eq!(
                atom.as_str(),
                "undef",
                "{label}: expected undef reason, got {}",
                atom.as_str()
            );
        }
        other => panic!("{label}: expected blocked undef exception, got {other:?}"),
    }
}

#[test]
fn pure_script_blocks_all_forbidden_surfaces_and_allows_pure_compute() {
    let jit_modes: &[bool] = if cfg!(feature = "jit") {
        &[false, true]
    } else {
        &[false]
    };

    for &enable_jit in jit_modes {
        let mut sandbox = ScriptSandbox::builder()
            .with_surface(SandboxSurface::PureScript)
            .with_beam_module(sec_probe_beam())
            .with_jit(enable_jit)
            .build()
            .expect("build PureScript sandbox");
        assert_eq!(sandbox.has_jit(), enable_jit);

        // Pure recursive + list + tuple computation works.
        let (tag, fib10, sum, rev): (Atom, i64, i64, Vec<i64>) = sandbox
            .eval_call(
                "sec_probe",
                "pure_compute",
                (10_i64, vec![1_i64, 2, 3]),
                100_000,
            )
            .expect("pure_compute");
        assert_eq!(tag.as_str(), "ok");
        assert_eq!(fib10, 55);
        assert_eq!(sum, (3 + 5 + 7));
        assert_eq!(rev, vec![7, 5, 3]);

        // An exception's reason prints in Erlang term syntax, exactly as
        // `erlang:display/1` prints it on the pinned OTP.
        let raised = sandbox
            .eval_call::<OwnedTerm>("sec_probe", "raise_rule_error", (7_i64,), 100_000)
            .expect_err("raise_rule_error raises");
        assert_eq!(
            raised.to_string(),
            r#"script raised error:{bad_rule,7,[<<"tier">>,1.500000e+00]}"#
        );

        // A reason built from shared subterms prints 2^14 leaves in full; the
        // message stops at its cap and the whole term stays in `reason`.
        let shared = sandbox
            .eval_call::<OwnedTerm>("sec_probe", "raise_shared", (14_i64,), 100_000)
            .expect_err("raise_shared raises");
        let message = shared.to_string();
        assert!(message.starts_with("script raised error:{{{{"), "{message}");
        assert!(message.ends_with("..."), "{message}");
        assert!(message.len() <= "script raised error:".len() + 1024 + 3);
        let ScriptEvalError::Exception { reason, .. } = shared else {
            panic!("expected an exception, got {shared:?}");
        };
        assert_eq!(reason.display_limited(6), "{{{{{{...");
        drop(reason);
        // The sandbox gets back the memory the exception used and keeps working.
        assert_eq!(
            sandbox
                .eval_call::<i64>("sec_probe", "allowed_helper", (1_i64,), 100_000)
                .expect("a call after a large exception"),
            11
        );

        // Pure map roundtrip works.
        let mut input_map = BTreeMap::new();
        input_map.insert("alpha".to_owned(), 4_i64);
        input_map.insert("beta".to_owned(), 9_i64);
        let out_map: BTreeMap<String, i64> = sandbox
            .eval_call("sec_probe", "map_roundtrip", (input_map,), 100_000)
            .expect("map_roundtrip");
        assert_eq!(out_map.get("count"), Some(&2));

        // Pure binary roundtrip works.
        let (parts, joined): (i64, Bytes) = sandbox
            .eval_call(
                "sec_probe",
                "bin_roundtrip",
                (Bytes::from(b"one,two,three".as_slice()),),
                100_000,
            )
            .expect("bin_roundtrip");
        assert_eq!(parts, 3);
        assert_eq!(joined.as_slice(), b"threetwoone");

        // All forbidden PureScript operations inside BEAM bytecode fail cleanly.
        for probe in [
            "call_self",
            "call_node",
            "call_spawn",
            "call_send_self",
            "call_ets_new",
            "call_os_cmd",
            "call_file_read",
            "call_put",
            "call_apply_os_cmd",
            "call_fun_self",
        ] {
            let res = sandbox.eval_call_raw("sec_probe", probe, &[], 50_000);
            assert_blocked_exception(res, &format!("jit={enable_jit} {probe}"));
        }

        // PureScript narrows `erlang:system_info/1` (`schedulers` -> `badarg`).
        match sandbox.eval_call_raw("sec_probe", "call_system_info_schedulers", &[], 50_000) {
            Err(ScriptEvalError::Exception { class, reason }) => {
                assert_eq!(class, "error");
                let atom = reason.as_atom().expect("system_info reason atom");
                assert!(
                    matches!(atom.as_str(), "badarg" | "undef"),
                    "expected badarg or undef for system_info(schedulers), got {}",
                    atom.as_str()
                );
            }
            other => panic!("expected narrowed system_info error, got {other:?}"),
        }

        // PureScript also blocks arbitrary dynamic atom creation via `binary_to_atom/2`.
        let dyn_atom_err = sandbox.eval_call::<i64>(
            "sec_probe",
            "atom_bomb",
            (Bytes::from(b"blocked_dyn_".as_slice()), 1_i64),
            50_000,
        );
        assert_blocked_exception(
            dyn_atom_err.map(|_| OwnedTerm::from(0_i64)),
            "PureScript atom_bomb",
        );

        // Direct top-level forbidden eval_call returns Undef.
        for (m, f, args) in [
            ("erlang", "self", vec![]),
            ("erlang", "node", vec![]),
            ("os", "cmd", vec![OwnedTerm::from("id")]),
            ("file", "read_file", vec![OwnedTerm::from("/etc/passwd")]),
        ] {
            let err = sandbox.eval_call_raw(m, f, &args, 50_000);
            assert!(
                matches!(err, Err(ScriptEvalError::Undef { .. })),
                "jit={enable_jit} direct {m}:{f} expected Undef, got {err:?}"
            );
        }

        // Direct `erlang:system_info(schedulers)` is narrowed to `badarg` under PureScript.
        let sys_err = sandbox.eval_call_raw(
            "erlang",
            "system_info",
            &[OwnedTerm::encode(&Atom::known("schedulers")).expect("encode atom")],
            50_000,
        );
        match sys_err {
            Err(ScriptEvalError::Exception { class, reason }) => {
                assert_eq!(class, "error");
                let atom = reason.as_atom().expect("system_info reason atom");
                assert!(matches!(atom.as_str(), "badarg" | "undef"));
            }
            other => {
                panic!("jit={enable_jit} direct erlang:system_info expected error, got {other:?}")
            }
        }
    }
}

#[test]
fn allowed_modules_and_surface_escalation_enforce_capabilities() {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_allowed_modules(AllowedModules::allow_only(["sec_probe", "lists"]))
        .with_beam_modules([sec_probe_beam(), extra_helper_beam()])
        .build()
        .expect("build allowlisted sandbox");

    let ok_val: i64 = sandbox
        .eval_call("sec_probe", "allowed_helper", (5_i64,), 50_000)
        .expect("allowlisted module callable");
    assert_eq!(ok_val, 15);

    let blocked = sandbox.eval_call::<i64>("extra_helper", "triple", (5_i64,), 50_000);
    assert!(
        matches!(blocked, Err(ScriptEvalError::Undef { .. })),
        "module outside AllowedModules must be rejected with Undef, got {blocked:?}"
    );

    // SupervisedActors unlocks erlang:self/0 while still blocking os:cmd/1.
    let mut actor_sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::SupervisedActors)
        .with_beam_module(sec_probe_beam())
        .build()
        .expect("build SupervisedActors sandbox");

    let self_pid = actor_sandbox
        .eval_call_raw("sec_probe", "call_self", &[], 50_000)
        .expect("SupervisedActors allows self()");
    assert!(self_pid.decode::<Pid>().is_ok());

    let os_blocked = actor_sandbox.eval_call_raw("sec_probe", "call_os_cmd", &[], 50_000);
    assert_blocked_exception(os_blocked, "SupervisedActors os:cmd");
}

#[test]
fn memory_atom_fuel_and_safe_binary_to_term_bombs_are_contained() {
    let mut mem_sandbox = ScriptSandbox::builder()
        .with_memory_quota(IsolateMemoryQuota {
            max_total_bytes: 512 * 1024,
            max_binary_bytes: 128 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::default()
        })
        .with_beam_module(sec_probe_beam())
        .build()
        .expect("build memory-bounded sandbox");

    // 1. Off-heap binary bomb fails with MemoryQuotaExceeded.
    let bin_err =
        mem_sandbox.eval_call::<Bytes>("sec_probe", "binary_bomb", (512 * 1024_i64,), 100_000);
    assert_eq!(bin_err, Err(ScriptEvalError::MemoryQuotaExceeded));

    // 2. Map bomb exceeds memory quota or fuel without crashing host.
    let map_err = mem_sandbox.eval_call::<i64>("sec_probe", "map_bomb", (10_000_i64,), 500_000);
    assert!(
        matches!(
            map_err,
            Err(ScriptEvalError::MemoryQuotaExceeded | ScriptEvalError::FuelExhausted { .. })
        ),
        "map bomb must be contained, got {map_err:?}"
    );

    // 3. Resetting heap leaves the sandbox healthy for normal calls.
    assert!(
        mem_sandbox.reset_heap(),
        "every residual process is retired"
    );
    let recovered: i64 = mem_sandbox
        .eval_call("sec_probe", "allowed_helper", (32_i64,), 50_000)
        .expect("sandbox remains healthy after bombs");
    assert_eq!(recovered, 42);

    // 4. Infinite recursion hits FuelExhausted cleanly and reaps actor.
    let fuel_err = mem_sandbox.eval_call::<i64>("sec_probe", "spin_forever", (0_i64,), 1_500);
    assert_eq!(
        fuel_err,
        Err(ScriptEvalError::FuelExhausted { budget_reds: 1_500 })
    );

    // 5. Unseen atom ETF binary_to_term is rejected by forced `[safe]` in PureScript.
    // External Term Format 131 + ATOM_UTF8_EXT (118) + len 18 + "never_seen_atom_99".
    let unseen_name = b"never_seen_atom_99";
    let mut etf_payload = vec![131_u8, 118, 0, unseen_name.len() as u8];
    etf_payload.extend_from_slice(unseen_name);
    let safe_decode_err = mem_sandbox.eval_call_raw(
        "sec_probe",
        "decode_unseen_atom_term",
        &[OwnedTerm::from(Bytes::from(etf_payload))],
        50_000,
    );
    assert!(
        matches!(safe_decode_err, Err(ScriptEvalError::Exception { .. })),
        "PureScript must force [safe] on binary_to_term, got {safe_decode_err:?}"
    );

    // 6. Atom delta cap blocks atom-table exhaustion with AtomLimitExceeded when atom creation is permitted.
    let mut atom_sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::SupervisedActors)
        .with_atom_delta_limit(128)
        .with_beam_module(sec_probe_beam())
        .build()
        .expect("build atom-capped sandbox");
    assert!(atom_sandbox.remaining_atom_delta() <= 128);
    let atom_err = atom_sandbox.eval_call::<i64>(
        "sec_probe",
        "atom_bomb",
        (Bytes::from(b"bomb_atom_".as_slice()), 200_i64),
        100_000,
    );
    assert_eq!(atom_err, Err(ScriptEvalError::AtomLimitExceeded));
    assert_eq!(atom_sandbox.remaining_atom_delta(), 0);
}

/// A sandbox that may create no atoms of its own still builds: the modules
/// every VM loads at startup take nothing from the guest's atom budget.
#[test]
fn a_zero_atom_budget_sandbox_builds_on_every_surface() {
    for surface in [
        SandboxSurface::PureScript,
        SandboxSurface::SupervisedActors,
        SandboxSurface::StatefulIsolate,
        SandboxSurface::VirtualNode,
        SandboxSurface::TrustedNode,
    ] {
        let mut sandbox = ScriptSandbox::builder()
            .with_surface(surface)
            .with_atom_delta_limit(0)
            .build()
            .unwrap_or_else(|e| panic!("{surface:?} sandbox with no atom budget: {e}"));
        assert_eq!(sandbox.remaining_atom_delta(), 0, "{surface:?}");
        if surface == SandboxSurface::TrustedNode {
            // The module off-scheduler native jobs park in is loaded too.
            let loaded = sandbox.eval_call_raw(
                "erlang",
                "module_loaded",
                &[
                    OwnedTerm::encode(&Atom::known("__dreamvm_dirty_typed_park"))
                        .expect("encode atom"),
                ],
                50_000,
            );
            assert_eq!(
                loaded
                    .expect("module_loaded")
                    .as_atom()
                    .map(|a| a.as_str().to_owned()),
                Some("true".to_owned())
            );
        }
    }
}

#[test]
fn app_zip_bytes_and_shared_boot_image_work_across_instances() {
    // Valid app ZIP loads all modules inside it.
    let zip_bytes = build_stored_zip(&[
        ("ebin/sec_probe.beam", sec_probe_beam()),
        ("ebin/extra_helper.beam", extra_helper_beam()),
    ]);
    let mut zip_sandbox = ScriptSandbox::builder()
        .with_app_zip_bytes(zip_bytes)
        .build()
        .expect("build sandbox from ZIP");
    let tripled: i64 = zip_sandbox
        .eval_call("extra_helper", "triple", (14_i64,), 50_000)
        .expect("triple from ZIP");
    assert_eq!(tripled, 42);

    // Corrupt ZIP is rejected cleanly at build().
    let bad_zip = ScriptSandbox::builder()
        .with_app_zip_bytes(b"not a zip archive")
        .build();
    assert!(
        matches!(bad_zip, Err(ScriptSandboxError::InvalidArchive(_))),
        "expected InvalidArchive, got {bad_zip:?}"
    );

    // PrevalidatedBootImage shares immutable boot state across multiple sandboxes.
    let mut vm = CoreVmIsolate::builder()
        .preload_boot_support(true)
        .with_beam_module(extra_helper_beam(), "extra_helper.beam")
        .build()
        .expect("build CoreVmIsolate for boot snapshot");
    let boot_image = Arc::new(
        PrevalidatedBootImage::from_bytes(
            &vm.capture_snapshot_before_listen()
                .expect("capture boot snapshot")
                .to_bytes(),
        )
        .expect("decode PrevalidatedBootImage"),
    );

    let mut iso_a = ScriptSandbox::builder()
        .with_boot_image(Arc::clone(&boot_image))
        .with_clock_entropy(ClockEntropyProvider::DeterministicSim {
            initial_ns: 1_000_000,
            step_ns: 1_000,
            entropy_seed: 42,
        })
        .build()
        .expect("build sandbox A from boot image");
    let mut iso_b = ScriptSandbox::builder()
        .with_boot_image(boot_image)
        .with_clock_entropy(ClockEntropyProvider::DeterministicSim {
            initial_ns: 2_000_000,
            step_ns: 1_000,
            entropy_seed: 99,
        })
        .build()
        .expect("build sandbox B from boot image");

    assert_eq!(
        iso_a
            .eval_call::<i64>("extra_helper", "triple", (7_i64,), 50_000)
            .expect("iso_a triple"),
        21
    );
    assert_eq!(
        iso_b
            .eval_call::<i64>("extra_helper", "triple", (11_i64,), 50_000)
            .expect("iso_b triple"),
        33
    );
}

#[test]
fn script_sandbox_5100_cycle_create_eval_drop_churn_is_bounded() {
    let module_bytes = extra_helper_beam();
    let mut last_snapshot = None;
    for cycle in 0..5_100_i64 {
        let mut sandbox = ScriptSandbox::builder()
            .with_beam_module(module_bytes)
            .build()
            .expect("build sandbox in churn loop");
        let out: i64 = sandbox
            .eval_call("extra_helper", "triple", (cycle,), 50_000)
            .expect("eval_call in churn loop");
        assert_eq!(out, cycle * 3);
        last_snapshot = Some(sandbox.memory_snapshot());
    }
    let snap = last_snapshot.expect("at least one churn cycle ran");
    assert!(
        snap.total_bytes() < 16 * 1024 * 1024,
        "churn sandbox memory must stay bounded, got {} bytes",
        snap.total_bytes()
    );
}

#[test]
fn vm_isolate_builder_seals_host_modules_before_boot_atoms_and_zero_delta_burn() {
    use dreamvm::embed::AtomLimit;
    use dreamvm::embed::{SlicePolicy, SlicePolicyError};
    use dreamvm::process::Atom;
    use dreamvm::process::raw::EtfTerm;
    use dreamvm::sandbox::{
        AuditEvent, AuditSink, CborVecAuditSink, ClockEntropyProvider, CodeLoadPolicy,
        IsolateBootError, IsolateConfig, IsolateId, SignedCodeVerifier, VirtualIoRealm,
    };
    use dreamvm_host_runtime::{ExecOutcome, IsolateOutcome, VmIsolate, VmIsolateConfig};

    // 1. Reject `SlicePolicy::Cooperative` when `.isolate_config(...)` is set (both fresh and snapshot).
    let coop_err = VmIsolate::builder()
        .isolate_config(IsolateConfig::new(IsolateId(401)))
        .slice_policy(SlicePolicy::Cooperative)
        .build()
        .err()
        .expect("cooperative slice policy must be rejected in SandboxedIsolate");
    assert!(
        matches!(
            coop_err,
            IsolateBootError::SlicePolicy(SlicePolicyError::CooperativeUnsupportedInIsolate)
        ),
        "expected CooperativeUnsupportedInIsolate, got {coop_err:?}"
    );

    // 2. Host `.with_beam_module(...)` burns 0 tenant `max_delta_atoms` and cannot be shadowed
    //    under `CodeLoadPolicy::Ed25519Signed` (`boot_module_shadow` fires before signature verification).
    let verifier = SignedCodeVerifier::new(vec![[0x5A_u8; 32]]);
    let audit = CborVecAuditSink::new();
    let audit_sink: Arc<dyn AuditSink> = audit.clone();
    let realm = VirtualIoRealm {
        code_load: CodeLoadPolicy::Ed25519Signed { verifier },
        ..VirtualIoRealm::strict_pure()
    };
    let iso_cfg = IsolateConfig::new(IsolateId(402))
        .with_max_delta_atoms(4)
        .with_io_realm(realm)
        .with_audit_sink(audit_sink);

    let host_beam = extra_helper_beam();
    let mut isolate = VmIsolate::builder()
        .isolate_config(iso_cfg)
        .with_beam_module(host_beam, "extra_helper.beam")
        .max_turns(123_456)
        .seed(0xDEAD_BEEF_1234_5678)
        .build()
        .expect("build sandboxed isolate with host module");

    assert_eq!(
        isolate.atoms().delta_len(),
        0,
        "host-supplied .beam module and boot support must burn zero tenant delta atoms"
    );
    assert_eq!(isolate.config().max_turns, 123_456);
    assert_eq!(isolate.config().seed, 0xDEAD_BEEF_1234_5678);

    // Attempt to dynamically load a module shadowing `extra_helper` via `erlang:load_module/2`:
    let shadow_outcome = isolate
        .call_with_fuel(
            "erlang",
            "load_module",
            &[
                EtfTerm::Atom(Atom::known("extra_helper")),
                EtfTerm::Binary(host_beam.to_vec()),
            ],
            50_000,
        )
        .expect("call erlang:load_module");
    let IsolateOutcome::Completed(ExecOutcome::Value(EtfTerm::Tuple(elems))) = &shadow_outcome
    else {
        panic!("expected tuple error from erlang:load_module, got {shadow_outcome:?}");
    };
    assert_eq!(
        elems.first(),
        Some(&EtfTerm::Atom(Atom::known("error"))),
        "host-supplied .with_beam_module must be protected in boot_atoms against tenant shadowing"
    );
    let records = audit.decode_records().expect("decode audit records");
    assert!(
        records.iter().any(|r| matches!(
            &r.event,
            AuditEvent::CodeLoadRejected { module, reason }
                if module == "extra_helper" && reason == "boot_module_shadow"
        )),
        "audit log must record boot_module_shadow rejection, got {records:?}"
    );

    // 3. Explicit `.seed(...)` and `.max_turns(...)` are preserved with `.boot_image(...)`,
    //    and `.slice_policy(Cooperative)` is rejected on snapshot + isolate_config too.
    let mut base_vm = VmIsolate::new();
    let image = Arc::new(
        base_vm
            .capture_snapshot_before_listen()
            .expect("capture boot snapshot"),
    );
    let snap_coop_err = VmIsolate::builder()
        .boot_image(Arc::clone(&image))
        .isolate_config(IsolateConfig::new(IsolateId(403)))
        .slice_policy(SlicePolicy::Cooperative)
        .build()
        .err()
        .expect("cooperative slice policy must be rejected on snapshot isolate");
    assert!(matches!(
        snap_coop_err,
        IsolateBootError::SlicePolicy(SlicePolicyError::CooperativeUnsupportedInIsolate)
    ));

    let restored = VmIsolate::builder()
        .boot_image(Arc::clone(&image))
        .seed(0x0102_0304_0506_0708)
        .max_turns(42_424)
        .build()
        .expect("restore snapshot with explicit seed");
    assert_eq!(restored.config().seed, 0x0102_0304_0506_0708);
    assert_eq!(restored.config().max_turns, 42_424);

    // 4. `VmIsolateConfig::default()` starts with an empty environment so passing `.vm_config(...)`
    //    into `.isolate_config(...)` never leaks host OS environment variables into `os:getenv/0,1`.
    assert!(
        std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        "host test process has CARGO_MANIFEST_DIR set"
    );
    let mut env_iso = VmIsolate::builder()
        .vm_config(VmIsolateConfig {
            schedulers: 1,
            max_turns: 50_000,
            ..VmIsolateConfig::default()
        })
        .isolate_config(IsolateConfig::new(IsolateId(404)))
        .build()
        .expect("build isolate with VmIsolateConfig::default()");
    let all_env = env_iso
        .call_with_fuel("os", "env", &[], 20_000)
        .expect("call os:env/0");
    assert_eq!(
        all_env,
        IsolateOutcome::Completed(ExecOutcome::Value(EtfTerm::Nil)),
        "sandboxed isolate must start with an empty os:env/0 table"
    );
    let key_chars = EtfTerm::List {
        elements: b"CARGO_MANIFEST_DIR"
            .iter()
            .map(|&b| EtfTerm::SmallInteger(b))
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    };
    let one_env = env_iso
        .call_with_fuel("os", "getenv", std::slice::from_ref(&key_chars), 20_000)
        .expect("call os:getenv/1");
    assert_eq!(
        one_env,
        IsolateOutcome::Completed(ExecOutcome::Value(EtfTerm::Atom(Atom::known("false")))),
        "sandboxed isolate must not expose host CARGO_MANIFEST_DIR"
    );
    let inherit_err = VmIsolate::builder()
        .inherit_host_env()
        .isolate_config(IsolateConfig::new(IsolateId(405)))
        .build()
        .err()
        .expect("inherit_host_env must be rejected in SandboxedIsolate");
    assert!(matches!(inherit_err, IsolateBootError::InvalidConfig(_)));

    let mut host_env_vm = VmIsolate::builder()
        .inherit_host_env()
        .build()
        .expect("non-sandboxed VmIsolate with explicit inherit_host_env");
    let host_one = host_env_vm
        .run_scheduled_etf("os", "getenv", &[key_chars])
        .expect("os:getenv/1 with inherit_host_env");
    assert!(
        matches!(host_one, ExecOutcome::Value(EtfTerm::List { .. })),
        "explicit inherit_host_env must expose host env to non-sandboxed VmIsolate, got {host_one:?}"
    );

    // 5. Effective builder resolution on snapshot restore:
    //    - `.multi_threaded(false)` overrides a base `.vm_config(...)` with `multi_threaded: true`
    //    - base `.vm_config(...)` `atom_limit` is validated against snapshot `frozen_atoms`
    //    - default `DEFAULT_SEED` on `.vm_config(...)` does NOT override `DeterministicSim` seed or
    //      skip fresh snapshot reseeding.
    let mt_overridden = VmIsolate::builder()
        .boot_image(Arc::clone(&image))
        .vm_config(VmIsolateConfig {
            multi_threaded: true,
            max_turns: 77_777,
            ..VmIsolateConfig::default()
        })
        .multi_threaded(false)
        .build()
        .expect(".multi_threaded(false) must override base vm_config.multi_threaded = true");
    assert!(!mt_overridden.config().multi_threaded);
    assert_eq!(mt_overridden.config().max_turns, 77_777);
    assert_ne!(
        mt_overridden.config().seed,
        VmIsolateConfig::DEFAULT_SEED,
        "DEFAULT_SEED in base vm_config must still reseed fresh entropy on snapshot restore"
    );

    let tiny_atom_limit = AtomLimit::new(8_192).expect("minimum AtomLimit");
    // Pre-intern > 8,192 frozen atoms into a snapshot image and verify base `vm_config.atom_limit` rejects it:
    let mut many_atoms_vm = VmIsolate::new();
    for idx in 0..8_300 {
        let _ = many_atoms_vm
            .atoms()
            .intern(&format!("snap_atom_cap_probe_{idx}"));
    }
    let big_atom_image = Arc::new(
        many_atoms_vm
            .capture_snapshot_before_listen()
            .expect("capture snapshot with >8192 atoms"),
    );
    let atom_cap_err = VmIsolate::builder()
        .boot_image(Arc::clone(&big_atom_image))
        .vm_config(VmIsolateConfig {
            atom_limit: tiny_atom_limit,
            ..VmIsolateConfig::default()
        })
        .build()
        .err()
        .expect("base vm_config.atom_limit must reject oversized snapshot frozen_atoms");
    assert!(
        matches!(atom_cap_err, IsolateBootError::InvalidConfig(ref msg) if msg.contains("atom_limit")),
        "expected atom_limit InvalidConfig error, got {atom_cap_err:?}"
    );

    let det_iso = VmIsolate::builder()
        .vm_config(VmIsolateConfig {
            max_turns: 10_000,
            ..VmIsolateConfig::default()
        })
        .isolate_config(
            IsolateConfig::new(IsolateId(406)).with_io_realm(VirtualIoRealm {
                clock_entropy: ClockEntropyProvider::DeterministicSim {
                    initial_ns: 1_000_000,
                    step_ns: 1_000,
                    entropy_seed: 0xCAFE_BEEF_9999_1111,
                },
                ..VirtualIoRealm::strict_pure()
            }),
        )
        .build()
        .expect("build DeterministicSim isolate with base vm_config");
    assert_eq!(
        det_iso.config().seed,
        0xCAFE_BEEF_9999_1111,
        "DEFAULT_SEED in base vm_config must not override DeterministicSim entropy_seed"
    );
}

#[test]
fn results_handed_to_the_host_release_their_quota() {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_beam_module(sec_probe_beam())
        .build()
        .expect("build PureScript sandbox");
    let call = |sandbox: &mut ScriptSandbox| {
        let _: (Atom, i64, i64, Vec<i64>) = sandbox
            .eval_call(
                "sec_probe",
                "pure_compute",
                (10_i64, vec![1_i64; 50]),
                100_000,
            )
            .expect("pure_compute");
        let _ = sandbox
            .eval_call::<OwnedTerm>("sec_probe", "raise_rule_error", (7_i64,), 100_000)
            .expect_err("raise_rule_error raises");
    };
    call(&mut sandbox);
    let settled = sandbox.memory_snapshot().processes_bytes;
    for _ in 0..200 {
        call(&mut sandbox);
    }
    let after = sandbox.memory_snapshot().processes_bytes;
    // Each call's result and exception are freed on the host; the account
    // must see those frees, or it grows by about a kilobyte per call.
    assert!(
        after <= settled + 16 * 1024,
        "process bytes grew from {settled} to {after} over 200 calls"
    );

    // An off-heap binary handed to the host is the host's copy: the sandbox's
    // buffer is released with the call.
    let before = sandbox.memory_snapshot().binary_bytes;
    let bytes: Bytes = sandbox
        .eval_call("sec_probe", "binary_bomb", (4096_i64,), 100_000)
        .expect("a 4 KiB binary");
    assert_eq!(bytes.len(), 4096);
    drop(bytes);
    assert_eq!(sandbox.memory_snapshot().binary_bytes, before);
}

#[test]
fn a_raised_reason_larger_than_the_memory_quota_is_refused() {
    const QUOTA: usize = 8 * 1024 * 1024;
    let build = |on_exhaustion| {
        ScriptSandbox::builder()
            .with_surface(SandboxSurface::SupervisedActors)
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: QUOTA,
                on_exhaustion,
                ..IsolateMemoryQuota::default()
            })
            .with_beam_module(sec_probe_beam())
            .build()
            .expect("build memory-bounded sandbox")
    };
    let mut sandbox = build(ExhaustionPolicy::RaiseSystemLimit);

    // A reason that fits comes back whole.
    let fits = sandbox
        .eval_call::<OwnedTerm>("sec_probe", "raise_shared", (2_i64,), 100_000)
        .expect_err("raise_shared raises");
    let ScriptEvalError::Exception { class, reason } = fits else {
        panic!("expected an exception, got {fits:?}");
    };
    assert_eq!(class, "error");
    assert_eq!(reason.display_limited(1024), "{{leaf,leaf},{leaf,leaf}}");

    // 2^16 references to `leaf` fit: the copies out of the process, including
    // the one its completion record keeps, stay within the quota on the way to
    // the host.
    let near = sandbox
        .eval_call::<OwnedTerm>("sec_probe", "raise_shared", (16_i64,), 100_000)
        .expect_err("raise_shared raises");
    assert!(
        matches!(near, ScriptEvalError::Exception { .. }),
        "expected an exception, got {near}"
    );
    let peak = sandbox.memory_snapshot().processes_peak_bytes;
    assert!(
        peak <= QUOTA,
        "a fitting reason peaked at {peak} process bytes"
    );

    // 2^40 references to `leaf` cannot be copied out within 8 MiB: the copy
    // stops at the quota instead of expanding the term.
    let refused = sandbox.eval_call::<OwnedTerm>("sec_probe", "raise_shared", (40_i64,), 100_000);
    assert_eq!(refused, Err(ScriptEvalError::MemoryQuotaExceeded));
    let peak = sandbox.memory_snapshot().processes_peak_bytes;
    assert!(
        peak <= QUOTA,
        "refusing the reason peaked at {peak} process bytes"
    );

    // A process watching it sees it killed.
    let watched: Atom = sandbox
        .eval_call("sec_probe", "watch_raise_shared", (40_i64,), 100_000)
        .expect("the watcher returns the DOWN reason");
    assert_eq!(watched.as_str(), "killed");

    // The sandbox keeps working.
    assert_eq!(
        sandbox
            .eval_call::<i64>("sec_probe", "allowed_helper", (1_i64,), 100_000)
            .expect("a call after a refused exception"),
        11
    );

    // Under `TerminateIsolate` the refusal ends the isolate.
    let mut terminating = build(ExhaustionPolicy::TerminateIsolate);
    assert_eq!(
        terminating.eval_call::<OwnedTerm>("sec_probe", "raise_shared", (40_i64,), 100_000),
        Err(ScriptEvalError::MemoryQuotaExceeded)
    );
}

#[test]
fn safe_vm_isolate_facade_load_eval_bridge_and_shutdown() {
    use dreamvm::sandbox::{
        EtfTerm, IsolateConfig, IsolateFuelBudget, IsolateId, IsolateOutcome, VirtualIoRealm,
        VmIsolateShutdownOutcome,
    };

    let cfg = IsolateConfig::new(IsolateId(9001)).with_io_realm(VirtualIoRealm::strict_pure());
    let iso = VmIsolate::new(cfg).expect("create safe VmIsolate");
    assert_eq!(iso.isolate_id(), IsolateId(9001));

    let loaded = iso
        .load_beam(extra_helper_beam())
        .expect("load_beam returns loaded module atom");
    assert_eq!(loaded.as_str(), "extra_helper");

    let typed: IsolateOutcome<i64> = iso
        .eval_call(
            "extra_helper",
            "triple",
            (14_i64,),
            IsolateFuelBudget::new(20_000),
        )
        .expect("eval_call triple");
    assert_eq!(typed, IsolateOutcome::Completed(42));

    let etf = iso
        .eval_etf(
            "extra_helper",
            "triple",
            &[EtfTerm::SmallInteger(5)],
            IsolateFuelBudget::new(20_000),
        )
        .expect("eval_etf triple");
    assert_eq!(etf, IsolateOutcome::Completed(EtfTerm::SmallInteger(15)));

    let snap = iso.memory_snapshot();
    assert!(snap.total_bytes() > 0);

    let (ep_a, ep_b) = iso.connect_bridge(IsolateId(9002), 1024);
    ep_a.send_etf(&EtfTerm::SmallInteger(7))
        .expect("bridge send within cap");
    let peer = VmIsolate::new(IsolateConfig::new(IsolateId(9002))).unwrap();
    assert_eq!(
        iso.deliver_bridge_message(&ep_b, "nonexistent_proc")
            .unwrap_err(),
        dreamvm::sandbox::IsolateBridgeError::EndpointMismatch
    );
    assert_eq!(
        peer.deliver_bridge_message(&ep_b, "nonexistent_proc")
            .unwrap_err(),
        dreamvm::sandbox::IsolateBridgeError::NoTarget("nonexistent_proc".to_owned())
    );

    let outcome = iso.stop_with_timeout(Duration::from_secs(1));
    assert_eq!(outcome, VmIsolateShutdownOutcome::Drained);
}

#[test]
fn vm_isolate_atom_delta_limit_blocks_unseen_mfa_and_args() {
    use dreamvm::codec::EncodeError;
    use dreamvm::sandbox::{
        AuditEvent, CborVecAuditSink, EtfTerm, IsolateConfig, IsolateEvalError, IsolateFuelBudget,
        IsolateId, IsolateOutcome, VirtualIoRealm, VmIsolate, VmIsolateShutdownOutcome,
    };

    // Freeze `extra_helper` / `triple` into a shared boot image, then boot a zero-delta
    // isolate from it so only already-frozen atoms are allowed.
    let template = VmIsolate::new(
        IsolateConfig::new(IsolateId(9002)).with_io_realm(VirtualIoRealm::strict_pure()),
    )
    .expect("create template VmIsolate");
    template
        .load_beam(extra_helper_beam())
        .expect("load extra_helper into template");
    let boot_image = template
        .capture_boot_image()
        .expect("capture boot image with extra_helper");
    assert_eq!(
        template.stop_with_timeout(Duration::from_secs(1)),
        VmIsolateShutdownOutcome::Drained
    );

    let audit = CborVecAuditSink::new();
    let cfg = IsolateConfig::new(IsolateId(9003))
        .with_max_delta_atoms(0)
        .with_io_realm(VirtualIoRealm::strict_pure())
        .with_audit_sink(audit.clone());
    let iso = VmIsolate::from_snapshot(&boot_image, cfg).expect("create zero-delta VmIsolate");
    let budget = IsolateFuelBudget::new(20_000);

    // Frozen module & function atoms succeed under both eval_call and eval_etf.
    let ok_typed: IsolateOutcome<i64> = iso
        .eval_call("extra_helper", "triple", (14_i64,), budget)
        .expect("frozen MFA succeeds under eval_call");
    assert_eq!(ok_typed, IsolateOutcome::Completed(42));
    let ok_etf = iso
        .eval_etf(
            "extra_helper",
            "triple",
            &[EtfTerm::SmallInteger(5)],
            budget,
        )
        .expect("frozen MFA succeeds under eval_etf");
    assert_eq!(ok_etf, IsolateOutcome::Completed(EtfTerm::SmallInteger(15)));

    // Unseen module, function, and argument atoms are blocked for eval_call.
    let err_call_mod = iso
        .eval_call::<i64>("unseen_mod_eval_call_9003", "triple", (1_i64,), budget)
        .expect_err("unseen module must fail under eval_call");
    assert!(
        matches!(
            err_call_mod,
            IsolateEvalError::Encode(EncodeError::SystemLimit)
        ),
        "expected Encode(SystemLimit) for unseen eval_call module, got {err_call_mod:?}"
    );

    let err_call_fun = iso
        .eval_call::<i64>(
            "extra_helper",
            "unseen_fun_eval_call_9003",
            (1_i64,),
            budget,
        )
        .expect_err("unseen function must fail under eval_call");
    assert!(
        matches!(
            err_call_fun,
            IsolateEvalError::Encode(EncodeError::SystemLimit)
        ),
        "expected Encode(SystemLimit) for unseen eval_call function, got {err_call_fun:?}"
    );

    let unseen_call_arg = Atom::from_utf8(b"unseen_arg_eval_call_9003").expect("valid atom");
    let err_call_arg = iso
        .eval_call::<i64>("extra_helper", "triple", (unseen_call_arg,), budget)
        .expect_err("unseen arg atom must fail under eval_call");
    assert!(
        matches!(
            err_call_arg,
            IsolateEvalError::Encode(EncodeError::SystemLimit)
        ),
        "expected Encode(SystemLimit) for unseen eval_call arg, got {err_call_arg:?}"
    );

    // Unseen module, function, and argument atoms (including nested) are blocked for eval_etf.
    let err_etf_mod = iso
        .eval_etf(
            "unseen_mod_eval_etf_9003",
            "triple",
            &[EtfTerm::SmallInteger(1)],
            budget,
        )
        .expect_err("unseen module must fail under eval_etf");
    assert!(
        matches!(
            err_etf_mod,
            IsolateEvalError::Encode(EncodeError::SystemLimit)
        ),
        "expected Encode(SystemLimit) for unseen eval_etf module, got {err_etf_mod:?}"
    );

    let err_etf_fun = iso
        .eval_etf(
            "extra_helper",
            "unseen_fun_eval_etf_9003",
            &[EtfTerm::SmallInteger(1)],
            budget,
        )
        .expect_err("unseen function must fail under eval_etf");
    assert!(
        matches!(
            err_etf_fun,
            IsolateEvalError::Encode(EncodeError::SystemLimit)
        ),
        "expected Encode(SystemLimit) for unseen eval_etf function, got {err_etf_fun:?}"
    );

    let unseen_etf_arg = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("ok")),
        EtfTerm::Atom(Atom::from_utf8(b"unseen_arg_eval_etf_9003").expect("valid atom")),
    ]);
    let err_etf_arg = iso
        .eval_etf("extra_helper", "triple", &[unseen_etf_arg], budget)
        .expect_err("unseen nested arg atom must fail under eval_etf");
    assert!(
        matches!(
            err_etf_arg,
            IsolateEvalError::Encode(EncodeError::SystemLimit)
        ),
        "expected Encode(SystemLimit) for unseen eval_etf arg, got {err_etf_arg:?}"
    );

    let exhausted_events = audit
        .decode_records()
        .expect("decode audit records")
        .into_iter()
        .filter(|r| matches!(r.event, AuditEvent::AtomDeltaExhausted { .. }))
        .count();
    assert!(
        exhausted_events >= 6,
        "expected at least 6 AtomDeltaExhausted audit records, got {exhausted_events}"
    );

    let outcome = iso.stop_with_timeout(Duration::from_secs(1));
    assert_eq!(outcome, VmIsolateShutdownOutcome::Drained);
}

#[test]
fn re_pathological_scan_respects_sandbox_fuel_and_exit_kill() {
    // 1. PureScript has pure-Rust `erly-pcre2` enabled by default and enforces fuel
    //    limits cooperatively on pathological non-backtracking scans (`\w+\d` on 200 KiB).
    let mut pure_sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_beam_module(sec_probe_beam())
        .build()
        .expect("build PureScript sandbox");

    let matched: OwnedTerm = pure_sandbox
        .eval_call("sec_probe", "re_pure_match", (), 100_000)
        .expect("re:run works in PureScript");
    assert_eq!(matched.display_limited(128), "{match,[{0,8},{6,2}]}");

    let started = std::time::Instant::now();
    let fuel_err = pure_sandbox
        .eval_call::<OwnedTerm>("sec_probe", "re_scan_pathological", (), 5_000)
        .expect_err("pathological 200 KiB \\w+\\d scan must exhaust 5000 fuel");
    let elapsed = started.elapsed();
    assert!(
        matches!(fuel_err, ScriptEvalError::FuelExhausted { .. }),
        "expected FuelExhausted, got {fuel_err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "fuel exhaustion took too long ({elapsed:?}); regex matcher must yield cooperatively"
    );

    // 2. SupervisedActors: `exit(Pid, kill)` interrupts a yielding regex scan in milliseconds.
    let mut actor_sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::SupervisedActors)
        .with_beam_module(sec_probe_beam())
        .build()
        .expect("build SupervisedActors sandbox");

    let started = std::time::Instant::now();
    let kill_reason: Atom = actor_sandbox
        .eval_call("sec_probe", "re_kill_yielding", (), 200_000)
        .expect("re_kill_yielding completes cleanly");
    let elapsed = started.elapsed();
    assert_eq!(kill_reason.as_str(), "killed");
    assert!(
        elapsed < Duration::from_secs(2),
        "exit(Pid, kill) took too long ({elapsed:?}); regex matcher must yield cooperatively"
    );
}

#[test]
fn isolate_resume_decodes_the_same_pending_call_and_allows_cancellation() {
    use dreamvm::sandbox::{IsolateConfig, IsolateEvalError, IsolateFuelBudget, IsolateOutcome};

    let vm = VmIsolate::new(IsolateConfig::default().with_extension(7_u64)).unwrap();
    assert_eq!(vm.try_extension::<u64>().unwrap().as_deref(), Some(&7));
    let zero = IsolateFuelBudget::new(0);
    assert_eq!(
        vm.eval_call::<i64>("erlang", "abs", (-42_i64,), zero)
            .unwrap(),
        IsolateOutcome::FuelExhausted { consumed_reds: 0 },
    );
    assert!(matches!(
        vm.eval_raw("erlang", "abs", (-18_i64,), zero),
        Err(IsolateEvalError::CallInProgress)
    ));
    assert_eq!(
        vm.resume_with_fuel::<i64>(10_000).unwrap(),
        IsolateOutcome::Completed(42),
    );
    vm.eval_raw("erlang", "abs", (-18_i64,), zero).unwrap();
    assert!(vm.cancel_call());
    assert!(!vm.cancel_call());
    assert_eq!(
        vm.eval_raw("erlang", "abs", (-7_i64,), IsolateFuelBudget::new(10_000))
            .unwrap(),
        IsolateOutcome::Completed(OwnedTerm::from(7_i64)),
    );
    let _ = vm.stop();
}

#[test]
fn isolate_bridge_drains_for_the_owner_and_consumes_decode_failures() {
    use dreamvm::sandbox::{EtfTerm, IsolateBridgeError, IsolateConfig, IsolateId};

    let sender = VmIsolate::new(IsolateConfig::new(IsolateId(1))).unwrap();
    let receiver = VmIsolate::new(IsolateConfig::new(IsolateId(2))).unwrap();
    let (a, b) = sender.connect_bridge(receiver.isolate_id(), 1024);
    assert_eq!(receiver.bridge_recv_raw(&b), Ok(None));
    a.send(&(Atom::known("result"), 42_i64)).unwrap();
    a.send(&17_i64).unwrap();
    a.send_etf(&EtfTerm::Pid(Pid::new(Atom::known("node@host"), 1, 0, 0)))
        .unwrap();
    a.close();
    assert_eq!(
        sender.bridge_recv_raw(&b),
        Err(IsolateBridgeError::EndpointMismatch)
    );
    assert_eq!(
        receiver.bridge_recv::<(Atom, i64)>(&b),
        Ok(Some((Atom::known("result"), 42))),
    );
    assert!(matches!(
        receiver.bridge_recv::<String>(&b),
        Err(IsolateBridgeError::Decode(_))
    ));
    assert_eq!(
        receiver.bridge_recv_etf(&b),
        Ok(Some(EtfTerm::Atom(Atom::known("undefined"))))
    );
    assert_eq!(
        receiver.bridge_recv_raw(&b),
        Err(IsolateBridgeError::Closed)
    );
}

#[test]
fn isolate_bridge_refuses_resources_and_destination_quota() {
    use dreamvm::codec::EncodeError;
    use dreamvm::sandbox::{IsolateBridgeError, IsolateConfig, IsolateId};

    #[dreamvm::resources::resource]
    struct BridgeResource;

    let sender = VmIsolate::new(IsolateConfig::new(IsolateId(1))).unwrap();
    let receiver = VmIsolate::new(IsolateConfig::new(IsolateId(2)).with_memory_quota(
        IsolateMemoryQuota {
            max_binary_bytes: 4096,
            ..IsolateMemoryQuota::default()
        },
    ))
    .unwrap();
    let (a, b) = sender.connect_bridge(receiver.isolate_id(), 32 * 1024);
    let resource = dreamvm::resources::Resource::new(BridgeResource);
    assert_eq!(
        a.send(&resource),
        Err(IsolateBridgeError::Encode(
            EncodeError::MissingResourceTable
        ))
    );
    assert_eq!(receiver.bridge_recv_raw(&b), Ok(None));
    let baseline = receiver.memory_snapshot();
    let binary = Bytes::from(vec![7; 256]);
    a.send(&binary).unwrap();
    let detached = receiver.bridge_recv_raw(&b).unwrap().unwrap();
    assert_eq!(detached.as_bytes_cow().as_deref(), Some(binary.as_slice()));
    drop(detached);
    let after = receiver.memory_snapshot();
    assert_eq!(after.processes_bytes, baseline.processes_bytes);
    assert_eq!(after.binary_bytes, baseline.binary_bytes);
    a.send(&Bytes::from(vec![0; 8192])).unwrap();
    assert_eq!(
        receiver.bridge_recv_raw(&b),
        Err(IsolateBridgeError::QuotaRejected)
    );
    assert_eq!(receiver.bridge_recv_raw(&b), Ok(None));
}
