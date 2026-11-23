//! End-to-end integration and adversarial security tests for `Batch ISO-1`:
//! Multi-Tenant `CoreVm` Sandboxed Isolates (`SplitAtomTable`, per-isolate IC side-tables,
//! `IsolateMemoryQuota`, `IsolateFuelBudget`, `IsolateSchedulerPool`, `VirtualIoRealm`,
//! `Ed25519Signed` code loading, `IsolateBridge`, CBOR `AuditSink`, and redacted crashdumps).

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use dreamvm::{
    AuditEvent, BoundedMemFs, CborVecAuditSink, ClockEntropyProvider, CodeLoadPolicy, CodePath,
    CoreExecOutcome, CoreVm, ExhaustionPolicy, IpCidr, IsolateBridge, IsolateBridgeError,
    IsolateConfig, IsolateExitReason, IsolateFuelBudget, IsolateId, IsolateMemoryQuota,
    IsolateOutcome, IsolateSchedulerPool, PortCapability, PrevalidatedBootImage,
    SignedCodeVerifier, SocketProvider, VfsProvider, VirtualDuplexPipe, VirtualIoRealm,
    VirtualPortRegistry, attach_signed_beam_envelope, sign_beam_ed25519,
};
use dreamvm_logging::crashdump::{crashdump_to_json, write_crashdump};
use dreamvm_test_toolchain::{OtpInstallation, OtpOracleOutcome, OtpOraclePool};
use erly_etf::Term;
use ring::signature::{Ed25519KeyPair, KeyPair as _};

fn etf_int(n: i64) -> Term {
    if let Ok(u) = u8::try_from(n) {
        Term::SmallInteger(u)
    } else if let Ok(i) = i32::try_from(n) {
        Term::Integer(i)
    } else {
        panic!("test integer out of i32 range: {n}");
    }
}

const ISO_PROBE_ERL: &str = r#"
-module(iso_probe).
-export([
    flood_atoms/2,
    intern_single/1,
    poly_dispatch/3,
    poly_a/1,
    poly_b/1,
    alloc_refc_bins/2,
    flood_ets_tables/1,
    flood_ets_rows/2,
    spawn_storm/1,
    park_forever/0,
    mailbox_flood/1,
    spin_forever/1,
    sum_seq/1,
    sum_seq_acc/2,
    try_read_file/1,
    try_write_file/2,
    try_list_dir/1,
    try_socket_open/0,
    try_socket_connect_ipv4/5,
    try_gen_tcp_connect_ipv4/5,
    try_open_spawn_port/1,
    try_open_spawn_exec/1,
    exercise_virtual_port/2,
    try_load_nif/1,
    try_load_binary/2,
    call_dynamic_mod/3,
    sample_clock_and_entropy/0,
    start_bridge_inbox/0,
    read_bridge_inbox/0,
    start_forensics_actors/0
]).

flood_atoms(Prefix, Count) ->
    flood_atoms_loop(Prefix, 1, Count, ok).

flood_atoms_loop(_Prefix, I, Count, Last) when I > Count ->
    Last;
flood_atoms_loop(Prefix, I, Count, _Last) ->
    Bin = iolist_to_binary([Prefix, <<"_">>, integer_to_binary(I)]),
    Atom = binary_to_atom(Bin, utf8),
    flood_atoms_loop(Prefix, I + 1, Count, Atom).

intern_single(Bin) ->
    binary_to_atom(Bin, utf8).

poly_a(Map) -> maps:get(k_alpha, Map) + 1.
poly_b(Map) -> maps:get(k_beta, Map) * 2.

poly_dispatch(_FunName, _Map, 0) ->
    ok;
poly_dispatch(FunName, Map, N) ->
    _ = iso_probe:FunName(Map),
    poly_dispatch(FunName, Map, N - 1).

alloc_refc_bins(ChunkBytes, Count) ->
    Base = binary:copy(<<16#AA>>, ChunkBytes),
    alloc_bins_loop(Base, Count, []).

alloc_bins_loop(_Base, 0, Acc) ->
    length(Acc);
alloc_bins_loop(Base, N, Acc) ->
    Copy = <<Base/binary, N:32>>,
    alloc_bins_loop(Base, N - 1, [Copy | Acc]).

flood_ets_tables(Count) ->
    [ets:new(iso_flood_t, [set, public]) || _ <- lists:seq(1, Count)].

flood_ets_rows(RowBytes, Count) ->
    T = ets:new(iso_row_flood, [set, public]),
    Payload = lists:seq(1, max(1, RowBytes div 16)),
    lists:foreach(fun(I) -> ets:insert(T, {I, Payload}) end, lists:seq(1, Count)),
    ets:info(T, size).

spawn_storm(Count) ->
    Pids = [spawn(fun park_forever/0) || _ <- lists:seq(1, Count)],
    length(Pids).

park_forever() ->
    receive
        never_sent -> ok
    end.

mailbox_flood(Count) ->
    Target = spawn(fun park_forever/0),
    lists:foreach(fun(I) -> Target ! {msg, I} end, lists:seq(1, Count)),
    {Target, process_info(Target, message_queue_len)}.

spin_forever(N) ->
    spin_forever(N + 1).

sum_seq(N) ->
    sum_seq_acc(N, 0).

sum_seq_acc(0, Acc) ->
    Acc;
sum_seq_acc(N, Acc) ->
    sum_seq_acc(N - 1, Acc + N).

try_read_file(Path) ->
    file:read_file(Path).

try_write_file(Path, Bytes) ->
    file:write_file(Path, Bytes).

try_list_dir(Path) ->
    file:list_dir(Path).

try_socket_open() ->
    socket:open(inet, stream, tcp).

try_socket_connect_ipv4(A, B, C, D, Port) ->
    case socket:open(inet, stream, tcp) of
        {ok, Sock} ->
            Res = socket:connect(Sock, #{family => inet, addr => {A, B, C, D}, port => Port}),
            _ = socket:close(Sock),
            Res;
        Err ->
            Err
    end.

try_gen_tcp_connect_ipv4(A, B, C, D, Port) ->
    gen_tcp:connect({A, B, C, D}, Port, [binary, {active, false}], 250).

try_open_spawn_port(Cmd) ->
    open_port({spawn, Cmd}, [binary]).

try_open_spawn_exec(Exec) ->
    open_port({spawn_executable, Exec}, [binary]).

exercise_virtual_port(Name, Payload) ->
    P = open_port({spawn, Name}, [binary]),
    Reply = erlang:port_control(P, 7, Payload),
    erlang:port_close(P),
    iolist_to_binary(Reply).

try_load_nif(Path) ->
    erlang:load_nif(binary_to_list(Path), 0).

try_load_binary(ModAtom, BeamBytes) ->
    code:load_binary(ModAtom, "dynamic.beam", BeamBytes).

call_dynamic_mod(Mod, Fun, Arg) ->
    Mod:Fun(Arg).

sample_clock_and_entropy() ->
    T1 = erlang:monotonic_time(nanosecond),
    T2 = erlang:monotonic_time(nanosecond),
    Sys = erlang:system_time(nanosecond),
    Rand = crypto:strong_rand_bytes(16),
    {T1, T2, Sys, Rand}.

start_bridge_inbox() ->
    Parent = self(),
    Pid = spawn(fun() ->
        Parent ! {inbox_ready, self()},
        inbox_loop(none)
    end),
    register(inbox_srv, Pid),
    receive
        {inbox_ready, Pid} -> ok
    after 2000 ->
        error(timeout)
    end,
    erlang:yield(),
    ok.

inbox_loop(Last) ->
    receive
        {fetch_last, From} ->
            From ! {last_msg, Last},
            inbox_loop(Last);
        Incoming ->
            inbox_loop(Incoming)
    end.

read_bridge_inbox() ->
    inbox_srv ! {fetch_last, self()},
    receive
        {last_msg, Val} -> Val
    after 2000 ->
        error(timeout)
    end.

start_forensics_actors() ->
    Parent = self(),
    Pub = spawn(fun() ->
        put(public_key, <<"VISIBLE_PUBLIC_DATA">>),
        Parent ! {pub_ready, self()},
        park_forever()
    end),
    register(public_actor, Pub),
    Sec = spawn(fun() ->
        _ = process_flag(sensitive, true),
        put(api_secret, <<"TOP_SECRET_API_KEY_999">>),
        self() ! {vault_msg, <<"SECRET_MAILBOX_TOKEN_888">>},
        Parent ! {sec_ready, self()},
        park_forever()
    end),
    register(secret_actor, Sec),
    receive {pub_ready, Pub} -> ok after 2000 -> error(timeout) end,
    receive {sec_ready, Sec} -> ok after 2000 -> error(timeout) end,
    erlang:yield(),
    ok.
"#;

const SIGNED_PLUGIN_ERL: &str = r#"
-module(iso_signed_plugin).
-export([square_plus_one/1]).

square_plus_one(X) ->
    (X * X) + 1.
"#;

fn shared_boot_snapshot() -> &'static PrevalidatedBootImage {
    static SNAP: std::sync::OnceLock<PrevalidatedBootImage> = std::sync::OnceLock::new();
    SNAP.get_or_init(|| {
        let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
        let compiled = oracle
            .compile_erl(ISO_PROBE_ERL, Duration::from_secs(15))
            .expect("compile iso_probe.erl");
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let code_path = CodePath::from_dirs(otp.ebin_dirs().expect("OTP ebins"));
        let mut vm = CoreVm::with_config(dreamvm::CoreVmConfig {
            schedulers: 1,
            multi_threaded: false,
            ..dreamvm::CoreVmConfig::default()
        });
        vm.configure_code_path(code_path.clone());
        vm.ensure_kernel_io().expect("ensure_kernel_io");
        // Preload gen_tcp/inet/file/code so default-deny tests exercise real OTP modules without host disk reads.
        for mod_name in [
            "lists",
            "maps",
            "proplists",
            "gen",
            "gen_server",
            "proc_lib",
            "file",
            "filename",
            "inet",
            "inet_db",
            "inet_config",
            "inet_parse",
            "inet_udp",
            "inet_tcp",
            "gen_tcp",
            "socket",
            "socket_registry",
            "prim_socket",
            "crypto",
            "code",
        ] {
            if let Ok(atom) = erly_symbols::Atom::from_utf8(mod_name.as_bytes())
                && vm
                    .atoms()
                    .lookup(mod_name)
                    .and_then(|id| vm.code_server().active_id_of(id))
                    .is_none()
                && let Ok(Some(res)) = code_path.resolve_module(&atom)
            {
                vm.load_bytes(&res.bytes, &format!("{mod_name}.beam"))
                    .expect("preload OTP module");
            }
        }
        let _ = vm.run_scheduled_etf("inet_db", "start", &[]);
        vm.load_bytes(&compiled.bytes, "iso_probe.beam")
            .expect("load iso_probe");
        vm.capture_snapshot_before_listen()
            .expect("capture shared isolate snapshot")
    })
}

fn is_system_limit(out: &IsolateOutcome) -> bool {
    matches!(
        out,
        IsolateOutcome::Completed(CoreExecOutcome::Exception { class, reason })
            if class == "error"
                && matches!(reason, Term::Atom(a) if a.as_str() == "system_limit")
    )
}

#[test]
fn split_atom_table_caps_delta_and_isolates_siblings() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();
            let audit_a = CborVecAuditSink::new();
            let audit_b = CborVecAuditSink::new();

            let cfg_a = IsolateConfig::new(IsolateId(101))
                .with_max_delta_atoms(16)
                .with_io_realm(VirtualIoRealm::strict_pure())
                .with_audit_sink(audit_a.clone());
            let cfg_b = IsolateConfig::new(IsolateId(102))
                .with_max_delta_atoms(64)
                .with_io_realm(VirtualIoRealm::strict_pure())
                .with_audit_sink(audit_b.clone());

            let mut iso_a = CoreVm::isolate_from_snapshot(snap, cfg_a).expect("iso_a");
            let mut iso_b = CoreVm::isolate_from_snapshot(snap, cfg_b).expect("iso_b");

            // Flooding 32 new atoms in Isolate A (`max_delta_atoms = 16`) must raise `error:system_limit`.
            let out_a = iso_a
                .call_with_fuel(
                    "iso_probe",
                    "flood_atoms",
                    &[
                        Term::Binary(b"tenant_a_dyn".to_vec()),
                        Term::SmallInteger(32),
                    ],
                    200_000,
                )
                .expect("call flood_atoms on iso_a");
            assert!(
                is_system_limit(&out_a),
                "expected error:system_limit on delta atom exhaustion, got {out_a:?}"
            );

            let records_a = audit_a.decode_records().expect("decode CBOR audit");
            assert!(
                records_a.iter().any(|r| matches!(
                    r.event,
                    AuditEvent::AtomDeltaExhausted {
                        max_delta_atoms: 16,
                        ..
                    }
                )),
                "expected AtomDeltaExhausted CBOR audit event in Isolate A, got {records_a:?}"
            );

            // Isolate B (`max_delta_atoms = 64`) is 100% unaffected and interns 40 fresh atoms cleanly!
            let out_b = iso_b
                .call_with_fuel(
                    "iso_probe",
                    "flood_atoms",
                    &[
                        Term::Binary(b"tenant_b_dyn".to_vec()),
                        Term::SmallInteger(40),
                    ],
                    200_000,
                )
                .expect("call flood_atoms on iso_b");
            assert!(
                matches!(
                    &out_b,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Atom(a)))
                        if a.as_str() == "tenant_b_dyn_40"
                ),
                "Isolate B should intern its own delta atoms cleanly, got {out_b:?}"
            );
            assert!(
                iso_a.atoms().lookup("tenant_b_dyn_40").is_none(),
                "Isolate B's delta atoms must never leak into Isolate A"
            );
            assert_eq!(iso_a.atoms().frozen_len(), snap.frozen_atom_count());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn per_isolate_inline_caches_prevent_cross_tenant_pollution() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();
            let mut iso_1 = CoreVm::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(201)))
                .expect("iso_1");
            let mut iso_2 = CoreVm::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(202)))
                .expect("iso_2");

            // Verify underlying `.rodata` / shared `Insn` stream is shared zero-copy while `ExportIC`
            // and `MapKeyIC` slices have distinct addresses across isolates!
            let probe_atom = iso_1.atoms().lookup("iso_probe").unwrap();
            let cs1 = iso_1.code_server();
            let cs2 = iso_2.code_server();
            let mod_id = cs1.active_id_of(probe_atom).unwrap();
            let m1 = cs1.get_by_id(mod_id).unwrap();
            let m2 = cs2.get_by_id(mod_id).unwrap();
            assert_eq!(
                m1.insns.as_ptr(),
                m2.insns.as_ptr(),
                "BytecodeStream insns must be shared zero-copy across isolates"
            );
            if !m1.export_ics.is_empty() {
                assert_ne!(
                    m1.export_ics.as_ptr(),
                    m2.export_ics.as_ptr(),
                    "ExportIC side-tables must be private per isolate"
                );
            }
            if !m1.bif_ics.is_empty() {
                assert_ne!(
                    m1.bif_ics.as_ptr(),
                    m2.bif_ics.as_ptr(),
                    "BifIC side-tables must be private per isolate"
                );
            }

            let map_1 = Term::Map(vec![(
                Term::Atom(erly_symbols::Atom::known("k_alpha")),
                etf_int(10),
            )]);
            let map_2 = Term::Map(vec![
                (
                    Term::Atom(erly_symbols::Atom::known("extra")),
                    etf_int(0),
                ),
                (
                    Term::Atom(erly_symbols::Atom::known("k_beta")),
                    etf_int(20),
                ),
            ]);
            let r1 = iso_1
                .call_with_fuel(
                    "iso_probe",
                    "poly_dispatch",
                    &[
                        Term::Atom(erly_symbols::Atom::known("poly_a")),
                        map_1,
                        etf_int(1_000),
                    ],
                    500_000,
                )
                .unwrap();
            let r2 = iso_2
                .call_with_fuel(
                    "iso_probe",
                    "poly_dispatch",
                    &[
                        Term::Atom(erly_symbols::Atom::known("poly_b")),
                        map_2,
                        etf_int(1_000),
                    ],
                    500_000,
                )
                .unwrap();
            assert_eq!(
                r1,
                IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Atom(
                    erly_symbols::Atom::known("ok")
                )))
            );
            assert_eq!(
                r2,
                IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Atom(
                    erly_symbols::Atom::known("ok")
                )))
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn isolate_memory_quota_enforces_binary_ets_process_and_mailbox_ceilings_without_abort() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();

            // 1. Off-heap `RefcBin` bomb under `RaiseSystemLimit` -> raises `system_limit` + CBOR audit!
            {
                let audit = CborVecAuditSink::new();
                let quota = IsolateMemoryQuota {
                    max_total_bytes: 32 * 1024 * 1024,
                    max_binary_bytes: 128 * 1024,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let cfg = IsolateConfig::new(IsolateId(301))
                    .with_memory_quota(quota)
                    .with_io_realm(VirtualIoRealm::strict_pure())
                    .with_audit_sink(audit.clone());
                let mut iso = CoreVm::isolate_from_snapshot(snap, cfg).unwrap();
                let out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "alloc_refc_bins",
                        &[etf_int(8_192), etf_int(64)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&out),
                    "RefcBin bomb must raise system_limit without host abort, got {out:?}"
                );
                let recs = audit.decode_records().unwrap();
                assert!(
                    recs.iter().any(|r| matches!(
                        &r.event,
                        AuditEvent::MemoryHardRefusal { category, .. } if category.contains("binary")
                    )),
                    "expected binary MemoryHardRefusal in audit stream: {recs:?}"
                );
            }

            // 2. Off-heap `RefcBin` bomb under `TerminateIsolate` -> `IsolateOutcome::Terminated(MemoryQuotaExceeded)`!
            {
                let quota = IsolateMemoryQuota {
                    max_total_bytes: 32 * 1024 * 1024,
                    max_binary_bytes: 128 * 1024,
                    on_exhaustion: ExhaustionPolicy::TerminateIsolate,
                    ..IsolateMemoryQuota::default()
                };
                let cfg = IsolateConfig::new(IsolateId(302)).with_memory_quota(quota);
                let mut iso = CoreVm::isolate_from_snapshot(snap, cfg).unwrap();
                let out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "alloc_refc_bins",
                        &[etf_int(8_192), etf_int(64)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    matches!(
                        out,
                        IsolateOutcome::Terminated(IsolateExitReason::MemoryQuotaExceeded(_))
                    ),
                    "TerminateIsolate policy must terminate isolate cleanly, got {out:?}"
                );
            }

            // 3. ETS table count & ETS byte ceiling!
            {
                let base_tabs = snap.ets_table_count() as u32;
                let quota = IsolateMemoryQuota {
                    max_ets_tables: base_tabs + 2,
                    max_ets_bytes: 256 * 1024,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let mut iso = CoreVm::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(303)).with_memory_quota(quota),
                )
                .unwrap();
                let tab_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "flood_ets_tables",
                        &[etf_int(5)],
                        200_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&tab_out),
                    "exceeding max_ets_tables must raise system_limit, got {tab_out:?}"
                );

                let quota_bytes = IsolateMemoryQuota {
                    max_ets_tables: base_tabs + 16,
                    max_ets_bytes: 64 * 1024,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let mut iso_b = CoreVm::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(304)).with_memory_quota(quota_bytes),
                )
                .unwrap();
                let row_out = iso_b
                    .call_with_fuel(
                        "iso_probe",
                        "flood_ets_rows",
                        &[etf_int(4_096), etf_int(50)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&row_out),
                    "exceeding max_ets_bytes must raise system_limit, got {row_out:?}"
                );
            }

            // 4. Process spawn storm (`max_processes`) & mailbox overflow (`max_mailbox_messages = 6`)!
            {
                let audit = CborVecAuditSink::new();
                let quota = IsolateMemoryQuota {
                    max_processes: snap.actor_count() as u32 + 6,
                    max_mailbox_messages: 6,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let cfg = IsolateConfig::new(IsolateId(305))
                    .with_memory_quota(quota)
                    .with_io_realm(VirtualIoRealm::strict_pure())
                    .with_audit_sink(audit.clone());
                let mut iso = CoreVm::isolate_from_snapshot(snap, cfg).unwrap();
                let mb_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "mailbox_flood",
                        &[Term::SmallInteger(20)],
                        200_000,
                    )
                    .unwrap();
                if let IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(ref parts))) =
                    mb_out
                {
                    assert_eq!(
                        parts[1],
                        Term::Tuple(vec![
                            Term::Atom(erly_symbols::Atom::known("message_queue_len")),
                            Term::SmallInteger(6),
                        ]),
                        "mailbox queue must be capped at max_mailbox_messages = 6"
                    );
                } else {
                    panic!("unexpected mailbox_flood result: {mb_out:?}");
                }
                let recs = audit.decode_records().unwrap();
                assert!(
                    recs.iter()
                        .any(|r| matches!(r.event, AuditEvent::MailboxOverflow { limit: 6, .. })),
                    "expected MailboxOverflow audit event: {recs:?}"
                );

                let sp_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "spawn_storm",
                        &[Term::SmallInteger(30)],
                        200_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&sp_out),
                    "spawn storm past max_processes must raise system_limit, got {sp_out:?}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn fuel_budget_preemption_resumption_and_scheduler_pool_fairness() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let oracle = OtpOraclePool::global().expect("oracle");
            let compiled = oracle
                .compile_erl(ISO_PROBE_ERL, Duration::from_secs(15))
                .unwrap();
            let OtpOracleOutcome::Value(expected_sum_etf) = oracle
                .apply_etf(
                    &[(&compiled.module, &compiled.bytes)],
                    "iso_probe",
                    "sum_seq",
                    &[erly_etf::encode_with_prefix(&etf_int(25_000))],
                    Duration::from_secs(10),
                )
                .unwrap()
            else {
                panic!("expected oracle sum");
            };
            let expected_sum = erly_etf::decode_with_prefix(&expected_sum_etf).unwrap();

            let snap = shared_boot_snapshot();

            // 1. Infinite loop preempted cleanly at reduction slice boundary -> `FuelExhausted`.
            let mut runaway = CoreVm::isolate_from_snapshot(
                snap,
                IsolateConfig::new(IsolateId(401)).with_fuel(IsolateFuelBudget {
                    reds_per_slice: 4_000,
                    max_reds_per_window: 8_000,
                    window: Duration::from_millis(10),
                }),
            )
            .unwrap();
            let out = runaway
                .call_with_fuel(
                    "iso_probe",
                    "spin_forever",
                    &[Term::SmallInteger(0)],
                    12_000,
                )
                .unwrap();
            assert!(
                matches!(out, IsolateOutcome::FuelExhausted { consumed_reds } if consumed_reds >= 12_000),
                "infinite loop must preempt cleanly with FuelExhausted, got {out:?}"
            );

            // 2. Bounded computation preempted on initial slice and resumed across tranches to exact result!
            let mut resumable =
                CoreVm::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(402))).unwrap();
            let first = resumable
                .call_with_fuel(
                    "iso_probe",
                    "sum_seq",
                    &[etf_int(25_000)],
                    4_000,
                )
                .unwrap();
            assert!(
                matches!(first, IsolateOutcome::FuelExhausted { .. }),
                "25,000-step sum should exhaust 4,000-red initial slice, got {first:?}"
            );
            let mut final_res = None;
            for _ in 0..20 {
                let step = resumable.resume_with_fuel(8_000).unwrap();
                match step {
                    IsolateOutcome::FuelExhausted { .. } => continue,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(val)) => {
                        final_res = Some(val);
                        break;
                    }
                    other => panic!("unexpected resume outcome: {other:?}"),
                }
            }
            assert_eq!(
                final_res.as_ref(),
                Some(&expected_sum),
                "resumed isolate computation must match C-BEAM oracle"
            );

            // 3. `IsolateSchedulerPool` steps runaway Tenant 1 alongside healthy Tenant 2 without starvation!
            let mut healthy =
                CoreVm::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(403))).unwrap();
            let _ = healthy.spawn_background_beam_mfa(
                "iso_probe",
                "sum_seq",
                &[etf_int(500)],
            );
            let mut pool = IsolateSchedulerPool::new();
            let idx_runaway = pool.add_isolate(runaway);
            let idx_healthy = pool.add_isolate(healthy);
            let active = pool.step_round().expect("step_round");
            assert_eq!(active, 2);
            assert!(matches!(
                pool.last_outcome(idx_runaway),
                Some(IsolateOutcome::FuelExhausted { .. })
            ));
            assert!(matches!(
                pool.last_outcome(idx_healthy),
                Some(IsolateOutcome::Idle { .. } | IsolateOutcome::Completed(_))
            ));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn virtual_io_realm_default_deny_memfs_preopen_egress_ports_signed_code_clock_and_cbor_audit() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();
            let oracle = OtpOraclePool::global().expect("oracle");
            let plugin_compiled = oracle
                .compile_erl(SIGNED_PLUGIN_ERL, Duration::from_secs(15))
                .expect("compile iso_signed_plugin");

            let err_eacces = || {
                IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                    Term::Atom(erly_symbols::Atom::known("error")),
                    Term::Atom(erly_symbols::Atom::known("eacces")),
                ])))
            };

            // 1. Default-deny (`strict_pure`): denies host VFS, sockets, OS subprocesses, NIFs, and unsigned code!
            {
                let audit = CborVecAuditSink::new();
                let cfg = IsolateConfig::new(IsolateId(501))
                    .with_io_realm(VirtualIoRealm::strict_pure())
                    .with_audit_sink(audit.clone());
                let mut iso = CoreVm::isolate_from_snapshot(snap, cfg).unwrap();

                let vfs_r = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_read_file",
                        &[Term::Binary(b"/etc/hosts".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(vfs_r, err_eacces());

                let sock_r = iso
                    .call_with_fuel("iso_probe", "try_socket_open", &[], 100_000)
                    .unwrap();
                assert_eq!(sock_r, err_eacces());

                let port_r = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_open_spawn_port",
                        &[Term::Binary(b"echo pwned".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert!(
                    matches!(
                        &port_r,
                        IsolateOutcome::Completed(CoreExecOutcome::Exception { class, .. }) if class == "error"
                    ),
                    "open_port({{spawn, ...}}) must fail in DenySubprocess realm, got {port_r:?}"
                );

                let exec_r = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_open_spawn_exec",
                        &[Term::Binary(b"/bin/echo".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert!(matches!(
                    &exec_r,
                    IsolateOutcome::Completed(CoreExecOutcome::Exception { class, .. }) if class == "error"
                ));

                let nif_r = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_load_nif",
                        &[Term::Binary(b"./evil_nif".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    nif_r,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("error")),
                        Term::Atom(erly_symbols::Atom::known("capability_denied")),
                    ])))
                );

                let code_r = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_load_binary",
                        &[
                            Term::Atom(erly_symbols::Atom::known("iso_signed_plugin")),
                            Term::Binary(plugin_compiled.bytes.clone()),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert!(
                    matches!(
                        &code_r,
                        IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(parts)))
                            if parts.first() == Some(&Term::Atom(erly_symbols::Atom::known("error")))
                    ),
                    "FrozenBootOnly must reject dynamic code:load_binary, got {code_r:?}"
                );

                let recs = audit.decode_records().unwrap();
                assert!(recs.iter().any(|r| matches!(r.event, AuditEvent::VfsDenied { .. })));
                assert!(
                    recs.iter()
                        .any(|r| matches!(r.event, AuditEvent::NetEgressDenied { .. }))
                );
                assert!(recs.iter().any(|r| matches!(r.event, AuditEvent::PortDenied { .. })));
                assert!(
                    recs.iter()
                        .any(|r| matches!(r.event, AuditEvent::NifLoadRejected { .. }))
                );
                assert!(
                    recs.iter()
                        .any(|r| matches!(r.event, AuditEvent::CodeLoadRejected { .. }))
                );
            }

            // 2. `BoundedMemFs` (read/write + `enospc` past byte cap) & `VirtualRustPorts`!
            {
                let memfs = BoundedMemFs::new(64);
                let vports = VirtualPortRegistry::new();
                let pipe = VirtualDuplexPipe::new(4096);
                vports.register_control_fn("echo_svc", |_cmd, payload| {
                    let mut out = b"ACK:".to_vec();
                    out.extend_from_slice(payload);
                    Ok(out)
                });
                vports.register_pipe("pipe_svc", pipe);

                let mut realm = VirtualIoRealm::strict_pure();
                realm.vfs = VfsProvider::BoundedMemFs {
                    fs: memfs,
                    allow_bundle_reads: false,
                };
                realm.ports = PortCapability::VirtualRustPorts { registry: vports };

                let mut iso = CoreVm::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(502)).with_io_realm(realm),
                )
                .unwrap();

                let w_ok = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_write_file",
                        &[
                            Term::Binary(b"/note.txt".to_vec()),
                            Term::Binary(b"hello-memfs".to_vec()),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    w_ok,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Atom(
                        erly_symbols::Atom::known("ok")
                    )))
                );

                let r_ok = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_read_file",
                        &[Term::Binary(b"/note.txt".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    r_ok,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("ok")),
                        Term::Binary(b"hello-memfs".to_vec()),
                    ])))
                );

                let w_full = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_write_file",
                        &[
                            Term::Binary(b"/big.bin".to_vec()),
                            Term::Binary(vec![0xAB; 128]),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    w_full,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("error")),
                        Term::Atom(erly_symbols::Atom::known("enospc")),
                    ])))
                );

                let vp_reply = iso
                    .call_with_fuel(
                        "iso_probe",
                        "exercise_virtual_port",
                        &[
                            Term::Binary(b"echo_svc".to_vec()),
                            Term::Binary(b"ping".to_vec()),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    vp_reply,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Binary(
                        b"ACK:ping".to_vec()
                    )))
                );
            }

            // 3. `PreopenDir` traversal (`..`) & symlink escape prevention!
            #[cfg(unix)]
            {
                let tmp = tempfile::tempdir().unwrap();
                let preopen = tmp.path().join("sandbox_root");
                let outside = tmp.path().join("outside_secret.txt");
                std::fs::create_dir_all(&preopen).unwrap();
                std::fs::write(&outside, b"HOST_SECRET").unwrap();
                std::fs::write(preopen.join("allowed.txt"), b"ALLOWED_CONTENT").unwrap();
                std::os::unix::fs::symlink(&outside, preopen.join("escape_link.txt")).unwrap();

                let audit = CborVecAuditSink::new();
                let mut realm = VirtualIoRealm::strict_pure();
                realm.vfs = VfsProvider::PreopenDir {
                    root: preopen.clone(),
                    read_only: true,
                };
                let mut iso = CoreVm::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(503))
                        .with_io_realm(realm)
                        .with_audit_sink(audit),
                )
                .unwrap();

                let ok_in = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_read_file",
                        &[Term::Binary(b"/allowed.txt".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    ok_in,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("ok")),
                        Term::Binary(b"ALLOWED_CONTENT".to_vec()),
                    ])))
                );

                // `..` traversal blocked!
                let dotdot = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_read_file",
                        &[Term::Binary(b"/../outside_secret.txt".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(dotdot, err_eacces());

                // Symlink escape blocked!
                let sym = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_read_file",
                        &[Term::Binary(b"/escape_link.txt".to_vec())],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(sym, err_eacces());
            }

            // 4. `EgressAllowlist`: pre-connect blocks cloud metadata `169.254.169.254`, RFC1918 `10.0.0.1`,
            //    loopback `127.0.0.1`, and disallowed ports on BOTH `socket` AND `gen_tcp`!
            {
                let audit = CborVecAuditSink::new();
                let mut realm = VirtualIoRealm::strict_pure();
                realm.net = SocketProvider::EgressAllowlist {
                    cidrs: vec![IpCidr::parse("93.184.216.34/32").unwrap()],
                    allow_ports: vec![443],
                    allow_loopback_bind: false,
                    max_connects: 8,
                };
                let mut iso = CoreVm::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(504))
                        .with_io_realm(realm)
                        .with_audit_sink(audit),
                )
                .unwrap();

                for (a, b, c, d, port) in [
                    (169, 254, 169, 254, 80_i64), // Cloud IMDSv1/v2 metadata
                    (10, 0, 0, 1, 443_i64),       // RFC1918 private network
                    (127, 0, 0, 1, 443_i64),      // Host loopback
                    (93, 184, 216, 34, 8080_i64), // Disallowed port
                ] {
                    let s_res = iso
                        .call_with_fuel(
                            "iso_probe",
                            "try_socket_connect_ipv4",
                            &[
                                Term::SmallInteger(a),
                                Term::SmallInteger(b),
                                Term::SmallInteger(c),
                                Term::SmallInteger(d),
                                etf_int(port),
                            ],
                            100_000,
                        )
                        .unwrap();
                    assert_eq!(
                        s_res,
                        err_eacces(),
                        "socket:connect({a}.{b}.{c}.{d}:{port}) must be blocked pre-connect"
                    );

                    let tcp_res = iso
                        .call_with_fuel(
                            "iso_probe",
                            "try_gen_tcp_connect_ipv4",
                            &[
                                Term::SmallInteger(a),
                                Term::SmallInteger(b),
                                Term::SmallInteger(c),
                                Term::SmallInteger(d),
                                etf_int(port),
                            ],
                            100_000,
                        )
                        .unwrap();
                    assert!(
                        matches!(
                            &tcp_res,
                            IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(elems)))
                                if elems.first() == Some(&Term::Atom(erly_symbols::Atom::known("error")))
                        ),
                        "gen_tcp:connect({a}.{b}.{c}.{d}:{port}) must be blocked pre-connect, got {tcp_res:?}"
                    );
                }
            }

            // 5. `Ed25519Signed` code loading (accepts signed plugin, rejects unsigned & boot-module shadowing)
            //    + `CoarsenedClock` & `DeterministicSim` determinism!
            {
                let rng = ring::rand::SystemRandom::new();
                let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
                let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
                let pub_bytes: [u8; 32] = kp
                    .public_key()
                    .as_ref()
                    .try_into()
                    .expect("32-byte Ed25519 public key");

                let verifier = SignedCodeVerifier::new(vec![pub_bytes]);
                let audit = CborVecAuditSink::new();
                let mut realm = VirtualIoRealm::strict_pure();
                realm.code_load = CodeLoadPolicy::Ed25519Signed {
                    verifier: Arc::clone(&verifier),
                };
                realm.clock_entropy = ClockEntropyProvider::CoarsenedClock {
                    resolution_ns: 100_000,
                };

                let mut iso = CoreVm::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(505))
                        .with_io_realm(realm)
                        .with_audit_sink(audit.clone()),
                )
                .unwrap();

                // Unsigned plugin rejected!
                let unsigned_res = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_load_binary",
                        &[
                            Term::Atom(erly_symbols::Atom::known("iso_signed_plugin")),
                            Term::Binary(plugin_compiled.bytes.clone()),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert!(matches!(
                    &unsigned_res,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(elems)))
                        if elems.first() == Some(&Term::Atom(erly_symbols::Atom::known("error")))
                ));

                // Even validly signed `iso_probe` shadowing a boot module MUST be rejected (`boot_module_shadow`)!
                let shadow_sig = sign_beam_ed25519(&kp, "iso_probe", &plugin_compiled.bytes);
                verifier.register_detached_signature(
                    "iso_probe",
                    &plugin_compiled.bytes,
                    shadow_sig,
                );
                let shadow_res = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_load_binary",
                        &[
                            Term::Atom(erly_symbols::Atom::known("iso_probe")),
                            Term::Binary(plugin_compiled.bytes.clone()),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert!(matches!(
                    &shadow_res,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(elems)))
                        if elems.first() == Some(&Term::Atom(erly_symbols::Atom::known("error")))
                ));
                let recs = audit.decode_records().unwrap();
                assert!(recs.iter().any(|r| matches!(
                    &r.event,
                    AuditEvent::CodeLoadRejected { module, reason }
                        if module == "iso_probe" && reason == "boot_module_shadow"
                )));

                // Validly signed non-boot `iso_signed_plugin` loads via inline envelope and runs!
                let sig = sign_beam_ed25519(&kp, "iso_signed_plugin", &plugin_compiled.bytes);
                let signed_blob = attach_signed_beam_envelope(&plugin_compiled.bytes, &sig);
                let load_ok = iso
                    .call_with_fuel(
                        "iso_probe",
                        "try_load_binary",
                        &[
                            Term::Atom(erly_symbols::Atom::known("iso_signed_plugin")),
                            Term::Binary(signed_blob),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    load_ok,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("module")),
                        Term::Atom(erly_symbols::Atom::known("iso_signed_plugin")),
                    ])))
                );
                let call_ok = iso
                    .call_with_fuel(
                        "iso_probe",
                        "call_dynamic_mod",
                        &[
                            Term::Atom(erly_symbols::Atom::known("iso_signed_plugin")),
                            Term::Atom(erly_symbols::Atom::known("square_plus_one")),
                            Term::SmallInteger(7),
                        ],
                        100_000,
                    )
                    .unwrap();
                assert_eq!(
                    call_ok,
                    IsolateOutcome::Completed(CoreExecOutcome::Value(Term::SmallInteger(50)))
                );

                // Verify `CoarsenedClock` quantizes `monotonic_time(nanosecond)` to 100_000 ns multiples!
                let clk = iso
                    .call_with_fuel("iso_probe", "sample_clock_and_entropy", &[], 100_000)
                    .unwrap();
                if let IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(ref vals))) = clk {
                    let t1: i64 = match &vals[0] {
                        Term::SmallInteger(u) => i64::from(*u),
                        Term::Integer(i) => i64::from(*i),
                        Term::BigInt(b) => {
                            let mut buf = [0u8; 8];
                            let n = b.digits.len().min(8);
                            buf[..n].copy_from_slice(&b.digits[..n]);
                            let m = u64::from_le_bytes(buf) as i64;
                            if b.sign == erly_etf::Sign::Negative {
                                -m
                            } else {
                                m
                            }
                        }
                        other => panic!("expected integer t1: {other:?}"),
                    };
                    assert_eq!(
                        t1.rem_euclid(100_000),
                        0,
                        "CoarsenedClock(100us) must quantize monotonic_time(ns) to 100,000 ns multiples, got {t1}"
                    );
                } else {
                    panic!("unexpected sample_clock_and_entropy: {clk:?}");
                }

                // Verify `DeterministicSim` produces identical clock + CSPRNG trajectories across two runs!
                let make_sim = |id: u64| {
                    let mut r = VirtualIoRealm::strict_pure();
                    r.clock_entropy = ClockEntropyProvider::DeterministicSim {
                        initial_ns: 5_000_000,
                        step_ns: 250,
                        entropy_seed: 0xDEAD_BEEF_CAFE_2026,
                    };
                    CoreVm::isolate_from_snapshot(
                        snap,
                        IsolateConfig::new(IsolateId(id)).with_io_realm(r),
                    )
                    .unwrap()
                };
                let mut sim_a = make_sim(506);
                let mut sim_b = make_sim(507);
                let sample_a = sim_a
                    .call_with_fuel("iso_probe", "sample_clock_and_entropy", &[], 100_000)
                    .unwrap();
                let sample_b = sim_b
                    .call_with_fuel("iso_probe", "sample_clock_and_entropy", &[], 100_000)
                    .unwrap();
                assert_eq!(
                    sample_a, sample_b,
                    "DeterministicSim isolates with identical seed must produce byte-identical time & entropy"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn isolate_bridge_delta_atoms_and_redacted_crashdumps() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();
            let audit = CborVecAuditSink::new();

            let mut iso_a = CoreVm::isolate_from_snapshot(
                snap,
                IsolateConfig::new(IsolateId(601))
                    .with_max_delta_atoms(64)
                    .with_io_realm(VirtualIoRealm::strict_pure())
                    .with_audit_sink(audit.clone()),
            )
            .unwrap();
            let mut iso_b = CoreVm::isolate_from_snapshot(
                snap,
                IsolateConfig::new(IsolateId(602))
                    .with_max_delta_atoms(64)
                    .with_io_realm(VirtualIoRealm::strict_pure())
                    .with_audit_sink(audit.clone()),
            )
            .unwrap();

            // Scramble Isolate B's private delta atom indices first so raw delta atom IDs CANNOT accidentally align!
            let _ = iso_b
                .call_with_fuel(
                    "iso_probe",
                    "flood_atoms",
                    &[Term::Binary(b"b_padding".to_vec()), Term::SmallInteger(10)],
                    100_000,
                )
                .unwrap();

            // Intern a private delta atom in Isolate A (`>= N_frozen`).
            let a_atom_out = iso_a
                .call_with_fuel(
                    "iso_probe",
                    "intern_single",
                    &[Term::Binary(b"tenant_a_private_tag_xyz".to_vec())],
                    50_000,
                )
                .unwrap();
            let IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Atom(ref delta_atom_ref))) =
                a_atom_out
            else {
                panic!("expected delta atom");
            };
            let delta_atom = delta_atom_ref.clone();

            // Start registered receiver in Isolate B.
            let _ = iso_b
                .call_with_fuel("iso_probe", "start_bridge_inbox", &[], 100_000)
                .unwrap();

            let (ep_a, ep_b) =
                IsolateBridge::pair(IsolateId(601), IsolateId(602), 256, Some(audit.clone()));

            // Oversized message (> 256 B) refused!
            let too_big = Term::Binary(vec![0x42; 512]);
            assert!(matches!(
                ep_a.send(&too_big),
                Err(IsolateBridgeError::MessageTooLarge { max_bytes: 256, .. })
            ));

            // Compound message with private delta atom + forged PID sanitized & resolved by UTF-8 name!
            let forged_pid =
                erly_symbols::Pid::new(erly_symbols::Atom::known("nonode@nohost"), 9, 0, 0);
            let msg = Term::Tuple(vec![
                Term::Atom(delta_atom),
                Term::Binary(b"bridge-payload".to_vec()),
                Term::Pid(forged_pid),
            ]);
            ep_a.send(&msg).expect("ep_a.send within limit");
            assert!(
                ep_b.deliver_next_to_registered(&mut iso_b, "inbox_srv")
                    .expect("deliver to inbox_srv")
            );
            let _ = iso_b.run_with_fuel(50_000).unwrap();

            let received = iso_b
                .call_with_fuel("iso_probe", "read_bridge_inbox", &[], 100_000)
                .unwrap();
            assert_eq!(
                received,
                IsolateOutcome::Completed(CoreExecOutcome::Value(Term::Tuple(vec![
                    Term::Atom(
                        erly_symbols::Atom::from_utf8(b"tenant_a_private_tag_xyz").unwrap()
                    ),
                    Term::Binary(b"bridge-payload".to_vec()),
                    Term::Atom(erly_symbols::Atom::known("undefined")),
                ]))),
                "IsolateBridge must resolve delta atoms by UTF-8 string and strip forged PIDs"
            );

            // Verify partitioned & `process_flag(sensitive, true)` redacted crashdumps!
            let _ = iso_a
                .call_with_fuel("iso_probe", "start_forensics_actors", &[], 100_000)
                .unwrap();
            let dump_a = iso_a.capture_crashdump("quota_diagnostic");
            let mut cbor_bytes = Vec::new();
            write_crashdump(&dump_a, &mut cbor_bytes).expect("write_crashdump CBOR");
            let json_str = crashdump_to_json(&dump_a);

            let forensics = dump_a
                .isolate_forensics
                .as_ref()
                .expect("isolate_forensics populated");
            assert_eq!(forensics.isolate_id, Some(601));
            assert!(
                forensics
                    .delta_atoms
                    .iter()
                    .any(|s| s == "tenant_a_private_tag_xyz")
            );
            assert!(
                !forensics
                    .delta_atoms
                    .iter()
                    .any(|s| s.starts_with("b_padding")),
                "Isolate B atoms must never appear in Isolate A's crashdump"
            );

            // Public actor dictionary is visible; sensitive actor dictionary/mailbox/stack are redacted!
            assert!(
                json_str.contains("VISIBLE_PUBLIC_DATA"),
                "non-sensitive process forensics should appear in crashdump"
            );
            assert!(
                !json_str.contains("TOP_SECRET_API_KEY_999")
                    && !json_str.contains("SECRET_MAILBOX_TOKEN_888")
                    && !String::from_utf8_lossy(&cbor_bytes).contains("TOP_SECRET_API_KEY_999")
                    && !String::from_utf8_lossy(&cbor_bytes).contains("SECRET_MAILBOX_TOKEN_888"),
                "process_flag(sensitive, true) secrets MUST NEVER appear in crashdump CBOR or JSON"
            );
            let sensitive_proc = forensics
                .processes
                .iter()
                .find(|p| p.sensitive_redacted)
                .expect("sensitive process entry present");
            assert_eq!(sensitive_proc.stack_dump, "<<\"<redacted>\">>");
            assert_eq!(sensitive_proc.dictionary_dump, "<<\"<redacted>\">>");
            assert_eq!(sensitive_proc.messages_dump, "<<\"<redacted>\">>");
        })
        .unwrap()
        .join()
        .unwrap();
}
