//! End-to-end integration and adversarial security tests for `Batch ISO-1`:
//! Multi-Tenant `VmIsolate` Sandboxed Isolates (`SplitAtomTable`, per-isolate IC side-tables,
//! `IsolateMemoryQuota`, `IsolateFuelBudget`, `IsolateSchedulerPool`, `VirtualIoRealm`,
//! `Ed25519Signed` code loading, `IsolateBridge`, CBOR `AuditSink`, and redacted crashdumps).

#![cfg(all(feature = "beam-std", feature = "jit"))]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use dreamvm_host_runtime::core_vm::{
    AuditEvent, BoundedMemFs, CborVecAuditSink, ClockEntropyProvider, CodeLoadPolicy, CodePath,
    CoreJitBackend, ExecOutcome, ExhaustionPolicy, IpCidr, IsolateBootError, IsolateBridge,
    IsolateBridgeError, IsolateConfig, IsolateExitReason, IsolateFuelBudget, IsolateId,
    IsolateMemoryQuota, IsolateOutcome, IsolateQuotaKind, IsolateSchedulerPool, PortCapability,
    PrevalidatedBootImage, SignedCodeVerifier, SocketProvider, VfsProvider, VirtualDuplexPipe,
    VirtualIoRealm, VirtualPortRegistry, VmIsolate, attach_signed_beam_envelope, sign_beam_ed25519,
};
use dreamvm_host_runtime::logging::crashdump::{crashdump_to_json, write_crashdump};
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
    start_forensics_actors/0,
    bomb_list_forever/2,
    catch_bomb_list/0,
    plusplus_bomb/1,
    catch_plusplus_bomb/1,
    seq_overflow/1,
    catch_seq_overflow/1,
    churn_dead_bins/2,
    live_binary_copy/2,
    live_iolist_to_binary/2,
    live_term_to_binary/1,
    live_strong_rand_bytes/1,
    ets_insert_huge_tuple/1,
    ets_insert_huge_bin/1,
    ets_insert_new_batch_bins/2,
    ets_update_element_huge_bin/1,
    try_socket_sendmsg_ctrl_ipv4/5,
    try_socket_sendmmsg_ipv4/5,
    try_gen_tcp_fdopen/1,
    try_gen_tcp_netns_listen/1,
    try_socket_bind_unspecified_zero/0,
    try_socket_unbound_listen/0,
    try_prim_inet_unbound_listen/0,
    try_loopback_bind_and_listen/0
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

bomb_list_forever(N, Acc) ->
    bomb_list_forever(N + 1, [{N, N + 1, N + 2, N + 3} | Acc]).

catch_bomb_list() ->
    try bomb_list_forever(1, []) of
        _ -> unexpected_ok
    catch
        error:system_limit:Stack ->
            {caught_system_limit, is_list(Stack) andalso length(Stack) > 0}
    end.

plusplus_bomb(L) ->
    plusplus_bomb(L ++ L).

catch_plusplus_bomb(SeedLen) ->
    Seed = lists:seq(1, SeedLen),
    try plusplus_bomb(Seed) of
        _ -> unexpected_ok
    catch
        error:system_limit:Stack ->
            {caught_plusplus_limit, is_list(Stack) andalso length(Stack) > 0}
    end.

seq_overflow(N) ->
    length(lists:seq(1, N)).

catch_seq_overflow(N) ->
    try lists:seq(1, N) of
        L -> {ok, length(L)}
    catch
        error:system_limit -> caught_seq_limit
    end.

churn_dead_bins(_ChunkBytes, 0) ->
    ok;
churn_dead_bins(ChunkBytes, I) ->
    B1 = binary:copy(<<16#5A>>, ChunkBytes),
    B2 = <<B1/binary, I:64>>,
    Expected = ChunkBytes + 8,
    Expected = byte_size(B2),
    churn_dead_bins(ChunkBytes, I - 1).

live_binary_copy(ChunkBytes, Count) ->
    live_binary_copy_loop(ChunkBytes, Count, []).

live_binary_copy_loop(_ChunkBytes, 0, Acc) ->
    length(Acc);
live_binary_copy_loop(ChunkBytes, N, Acc) ->
    B = binary:copy(<<N:8>>, ChunkBytes),
    live_binary_copy_loop(ChunkBytes, N - 1, [B | Acc]).

live_iolist_to_binary(ChunkBytes, Repeats) ->
    Unit = binary:copy(<<16#77>>, ChunkBytes),
    IoList = lists:duplicate(Repeats, Unit),
    byte_size(iolist_to_binary(IoList)).

live_term_to_binary(ListLen) ->
    L = lists:seq(1, ListLen),
    byte_size(term_to_binary(L)).

live_strong_rand_bytes(Bytes) ->
    byte_size(crypto:strong_rand_bytes(Bytes)).

ets_insert_huge_tuple(Arity) ->
    T = ets:new(iso_huge_tup, [set, public]),
    BigTup = erlang:make_tuple(Arity, 42),
    ets:insert(T, {1, BigTup}).

ets_insert_huge_bin(ByteLen) ->
    T = ets:new(iso_huge_bin, [set, public]),
    BigBin = binary:copy(<<16#33>>, ByteLen),
    ets:insert(T, {1, BigBin}).

ets_insert_new_batch_bins(ByteLen, Count) ->
    T = ets:new(iso_batch_bins, [set, public]),
    BigBin = binary:copy(<<16#44>>, ByteLen),
    Rows = [{I, BigBin} || I <- lists:seq(1, Count)],
    ets:insert_new(T, Rows).

ets_update_element_huge_bin(ByteLen) ->
    T = ets:new(iso_upd_bin, [set, public]),
    true = ets:insert(T, {1, small}),
    BigBin = binary:copy(<<16#55>>, ByteLen),
    ets:update_element(T, 1, {2, BigBin}).

try_socket_sendmsg_ctrl_ipv4(A, B, C, D, Port) ->
    case socket:open(inet, dgram, udp) of
        {ok, Sock} ->
            Msg = #{
                iov => [<<"probe">>],
                addr => #{family => inet, addr => {A, B, C, D}, port => Port},
                ctrl => []
            },
            Res = socket:sendmsg(Sock, Msg),
            _ = socket:close(Sock),
            Res;
        Err ->
            Err
    end.

try_socket_sendmmsg_ipv4(A, B, C, D, Port) ->
    case socket:open(inet, dgram, udp) of
        {ok, Sock} ->
            Msgs = [
                #{
                    iov => [<<"probe1">>],
                    addr => #{family => inet, addr => {A, B, C, D}, port => Port}
                }
            ],
            Res = socket:sendmmsg(Sock, Msgs, [], nowait),
            _ = socket:close(Sock),
            Res;
        Err ->
            Err
    end.

try_gen_tcp_fdopen(Fd) ->
    gen_tcp:fdopen(Fd, [binary, {active, false}]).

try_gen_tcp_netns_listen(NetNsPath) ->
    gen_tcp:listen(0, [binary, {ip, {127, 0, 0, 1}}, {netns, binary_to_list(NetNsPath)}, {active, false}]).

try_socket_bind_unspecified_zero() ->
    case socket:open(inet, stream, tcp) of
        {ok, Sock} ->
            Res = socket:bind(Sock, #{family => inet, addr => {0, 0, 0, 0}, port => 0}),
            _ = socket:close(Sock),
            Res;
        Err ->
            Err
    end.

try_socket_unbound_listen() ->
    case socket:open(inet, stream, tcp) of
        {ok, Sock} ->
            Res = socket:listen(Sock),
            _ = socket:close(Sock),
            Res;
        Err ->
            Err
    end.

try_prim_inet_unbound_listen() ->
    case prim_inet:open(tcp, inet, stream) of
        {ok, S} ->
            Res = prim_inet:listen(S, 5),
            _ = prim_inet:close(S),
            Res;
        Err ->
            Err
    end.

try_loopback_bind_and_listen() ->
    {ok, Sock} = socket:open(inet, stream, tcp),
    ok = socket:bind(Sock, #{family => inet, addr => {127, 0, 0, 1}, port => 0}),
    ok = socket:listen(Sock),
    _ = socket:close(Sock),
    {ok, LSock} = gen_tcp:listen(0, [binary, {ip, {127, 0, 0, 1}}, {active, false}]),
    _ = gen_tcp:close(LSock),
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
        let mut vm = VmIsolate::with_config(dreamvm_host_runtime::core_vm::VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..dreamvm_host_runtime::core_vm::VmIsolateConfig::default()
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
            "prim_inet",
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
        IsolateOutcome::Completed(ExecOutcome::Exception { class, reason })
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

            let mut iso_a = VmIsolate::isolate_from_snapshot(snap, cfg_a).expect("iso_a");
            let mut iso_b = VmIsolate::isolate_from_snapshot(snap, cfg_b).expect("iso_b");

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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(a)))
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
            let mut iso_1 =
                VmIsolate::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(201)))
                    .expect("iso_1");
            let mut iso_2 =
                VmIsolate::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(202)))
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
                (Term::Atom(erly_symbols::Atom::known("extra")), etf_int(0)),
                (Term::Atom(erly_symbols::Atom::known("k_beta")), etf_int(20)),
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
                IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(
                    erly_symbols::Atom::known("ok")
                )))
            );
            assert_eq!(
                r2,
                IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(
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
                let mut iso = VmIsolate::isolate_from_snapshot(snap, cfg).unwrap();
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
                let mut iso = VmIsolate::isolate_from_snapshot(snap, cfg).unwrap();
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
                let mut iso = VmIsolate::isolate_from_snapshot(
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
                let mut iso_b = VmIsolate::isolate_from_snapshot(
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
                let mut iso = VmIsolate::isolate_from_snapshot(snap, cfg).unwrap();
                let mb_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "mailbox_flood",
                        &[Term::SmallInteger(20)],
                        200_000,
                    )
                    .unwrap();
                if let IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(ref parts))) =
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
            let mut runaway = VmIsolate::isolate_from_snapshot(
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
                VmIsolate::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(402))).unwrap();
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
                    IsolateOutcome::Completed(ExecOutcome::Value(val)) => {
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
            //    The healthy call is spawned with no fuel, so only the pool's round runs it.
            let mut healthy =
                VmIsolate::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(403))).unwrap();
            assert_eq!(
                healthy
                    .call_with_fuel("iso_probe", "sum_seq", &[etf_int(500)], 0)
                    .unwrap(),
                IsolateOutcome::FuelExhausted { consumed_reds: 0 }
            );
            let mut pool = IsolateSchedulerPool::new();
            let idx_runaway = pool.add_isolate(runaway);
            let idx_healthy = pool.add_isolate(healthy);
            let active = pool.step_round().expect("step_round");
            assert_eq!(active, 2);
            assert!(matches!(
                pool.last_outcome(idx_runaway),
                Some(Ok(dreamvm_host_runtime::TypedIsolateOutcome::FuelExhausted { .. }))
            ));
            assert_eq!(
                pool.last_outcome_etf(idx_healthy).unwrap().unwrap(),
                dreamvm_host_runtime::TypedIsolateOutcome::Completed(etf_int(500 * 501 / 2)),
                "the healthy tenant finishes its sum beside the runaway"
            );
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
                IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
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
                let mut iso = VmIsolate::isolate_from_snapshot(snap, cfg).unwrap();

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
                        IsolateOutcome::Completed(ExecOutcome::Exception { class, .. }) if class == "error"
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
                    IsolateOutcome::Completed(ExecOutcome::Exception { class, .. }) if class == "error"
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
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
                        IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(parts)))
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

                let mut iso = VmIsolate::isolate_from_snapshot(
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Binary(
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
                let mut iso = VmIsolate::isolate_from_snapshot(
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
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
                let mut iso = VmIsolate::isolate_from_snapshot(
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
                            IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(elems)))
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

                let mut iso = VmIsolate::isolate_from_snapshot(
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(elems)))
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(elems)))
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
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
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::SmallInteger(50)))
                );

                // Verify `CoarsenedClock` quantizes `monotonic_time(nanosecond)` to 100_000 ns multiples!
                let clk = iso
                    .call_with_fuel("iso_probe", "sample_clock_and_entropy", &[], 100_000)
                    .unwrap();
                if let IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(ref vals))) = clk {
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
                    VmIsolate::isolate_from_snapshot(
                        snap,
                        IsolateConfig::new(IsolateId(id)).with_io_realm(r),
                    )
                    .unwrap()
                };
                let mut sim_a = make_sim(506);
                let mut sim_b = make_sim(507);
                let sample = |sim: &mut VmIsolate| match sim
                    .call_with_fuel("iso_probe", "sample_clock_and_entropy", &[], 100_000)
                    .unwrap()
                {
                    IsolateOutcome::Completed(ExecOutcome::Value(value))
                        if matches!(&value, Term::Tuple(fields) if fields.len() == 4) =>
                    {
                        value
                    }
                    other => panic!("expected {{T1, T2, Sys, Rand}}, got {other:?}"),
                };
                let sample_a = sample(&mut sim_a);
                let sample_b = sample(&mut sim_b);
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
fn a_preopened_root_that_is_not_a_directory_fails_the_isolate_build() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let tmp = tempfile::tempdir().unwrap();
            let regular_file = tmp.path().join("plain_file");
            std::fs::write(&regular_file, b"not a directory").unwrap();
            for (id, root) in [
                (510, tmp.path().join("missing_root")),
                (511, regular_file),
            ] {
                let name = root.file_name().unwrap().to_string_lossy().into_owned();
                let mut realm = VirtualIoRealm::strict_pure();
                realm.vfs = VfsProvider::PreopenDir {
                    root,
                    read_only: true,
                };
                let built = VmIsolate::new_sandboxed_isolate(
                    IsolateConfig::new(IsolateId(id)).with_io_realm(realm),
                );
                assert!(
                    matches!(&built, Err(IsolateBootError::InvalidConfig(detail)) if detail.contains(&name)),
                    "preopened root {name} must fail the build, got {:?}",
                    built.err()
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

            let mut iso_a = VmIsolate::isolate_from_snapshot(
                snap,
                IsolateConfig::new(IsolateId(601))
                    .with_max_delta_atoms(64)
                    .with_io_realm(VirtualIoRealm::strict_pure())
                    .with_audit_sink(audit.clone()),
            )
            .unwrap();
            let mut iso_b = VmIsolate::isolate_from_snapshot(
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
            let IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(ref delta_atom_ref))) =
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
                ep_a.send_etf(&too_big),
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
            ep_a.send_etf(&msg).expect("ep_a.send within limit");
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
                IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
                    Term::Atom(erly_symbols::Atom::from_utf8(b"tenant_a_private_tag_xyz").unwrap()),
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

struct IsoTestJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

impl IsoTestJitBackend {
    fn new() -> Self {
        Self {
            engine: dreamvm_core_jit::SharedJitEngine::new(false).expect("SharedJitEngine::new"),
        }
    }
}

impl CoreJitBackend for IsoTestJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.engine
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .engine
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.engine.custom_beam_factory(reduction_budget))
    }
}

#[test]
fn isolate_heap_bomb_lists_seq_dead_refc_gc_bif_binaries_and_exact_ets_quotas() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();

            // 1. `[P0-1a]` Infinite `[N | Acc]` list/tuple bomb & `lists:seq(1, 5_000_000)` under
            //    BOTH `RaiseSystemLimit` and `TerminateIsolate` (and with JIT enabled)!
            let boot_baseline_bytes = {
                let probe =
                    VmIsolate::isolate_from_snapshot(snap, IsolateConfig::new(IsolateId(700)))
                        .unwrap();
                probe.isolate_quota_snapshot().unwrap().total_bytes()
            };
            let tight_total_ceiling = boot_baseline_bytes + 768 * 1024;
            for enable_jit in [false, true] {
                let quota_raise = IsolateMemoryQuota {
                    max_total_bytes: tight_total_ceiling,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let mut iso = VmIsolate::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(701)).with_memory_quota(quota_raise),
                )
                .unwrap();
                if enable_jit {
                    iso.set_jit_backend(Some(Box::new(IsoTestJitBackend::new())));
                }

                // Caught `[N | Acc]` infinite bomb (binding `:Stack`!) recovers cleanly and frees unwound heap!
                let caught = iso
                    .call_with_fuel("iso_probe", "catch_bomb_list", &[], 2_000_000)
                    .unwrap();
                assert_eq!(
                    caught,
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::from_utf8(b"caught_system_limit").unwrap()),
                        Term::Atom(erly_symbols::Atom::known("true")),
                    ]))),
                    "caught [N | Acc] bomb with :Stack (jit={enable_jit}) must raise catchable error:system_limit"
                );

                // Caught `L ++ L` doubling bomb (binding `:Stack`!) recovers cleanly and frees unwound heap!
                let caught_pp = iso
                    .call_with_fuel(
                        "iso_probe",
                        "catch_plusplus_bomb",
                        &[etf_int(64)],
                        2_000_000,
                    )
                    .unwrap();
                assert_eq!(
                    caught_pp,
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
                        Term::Atom(
                            erly_symbols::Atom::from_utf8(b"caught_plusplus_limit").unwrap()
                        ),
                        Term::Atom(erly_symbols::Atom::known("true")),
                    ]))),
                    "caught ++ bomb with :Stack (jit={enable_jit}) must raise catchable error:system_limit"
                );

                // Caught `lists:seq(1, 50_000)` (inline `OverflowScratch` path) & `lists:seq(1, 5_000_000)` (`lists.beam` loop)!
                for seq_len in [50_000_i64, 5_000_000_i64] {
                    let caught_seq = iso
                        .call_with_fuel(
                            "iso_probe",
                            "catch_seq_overflow",
                            &[etf_int(seq_len)],
                            5_000_000,
                        )
                        .unwrap();
                    assert_eq!(
                        caught_seq,
                        IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(
                            erly_symbols::Atom::from_utf8(b"caught_seq_limit").unwrap()
                        ))),
                        "lists:seq(1, {seq_len}) (jit={enable_jit}) must raise catchable error:system_limit"
                    );
                }

                // Isolate remains healthy after catching both bombs!
                let healthy_sum = iso
                    .call_with_fuel("iso_probe", "sum_seq", &[etf_int(100)], 50_000)
                    .unwrap();
                assert_eq!(
                    healthy_sum,
                    IsolateOutcome::Completed(ExecOutcome::Value(etf_int(5_050)))
                );

                // Under `TerminateIsolate`: both infinite `[N | Acc]` bomb and `lists:seq(1, 5_000_000)` halt isolate!
                let quota_term = IsolateMemoryQuota {
                    max_total_bytes: tight_total_ceiling,
                    on_exhaustion: ExhaustionPolicy::TerminateIsolate,
                    ..IsolateMemoryQuota::default()
                };
                let mut iso_term_bomb = VmIsolate::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(702)).with_memory_quota(quota_term),
                )
                .unwrap();
                if enable_jit {
                    iso_term_bomb.set_jit_backend(Some(Box::new(IsoTestJitBackend::new())));
                }
                let term_bomb_out = iso_term_bomb
                    .call_with_fuel(
                        "iso_probe",
                        "bomb_list_forever",
                        &[etf_int(1), Term::Nil],
                        2_000_000,
                    )
                    .unwrap();
                assert_eq!(
                    term_bomb_out,
                    IsolateOutcome::Terminated(IsolateExitReason::MemoryQuotaExceeded(Some(
                        IsolateQuotaKind::TotalBytes
                    ))),
                    "bomb_list_forever (jit={enable_jit}) under TerminateIsolate must halt with TotalBytes"
                );

                let mut iso_term_seq = VmIsolate::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(703)).with_memory_quota(quota_term),
                )
                .unwrap();
                if enable_jit {
                    iso_term_seq.set_jit_backend(Some(Box::new(IsoTestJitBackend::new())));
                }
                let term_seq_out = iso_term_seq
                    .call_with_fuel(
                        "iso_probe",
                        "seq_overflow",
                        &[etf_int(5_000_000)],
                        5_000_000,
                    )
                    .unwrap();
                assert_eq!(
                    term_seq_out,
                    IsolateOutcome::Terminated(IsolateExitReason::MemoryQuotaExceeded(Some(
                        IsolateQuotaKind::TotalBytes
                    ))),
                    "lists:seq(1, 5_000_000) (jit={enable_jit}) under TerminateIsolate must halt with TotalBytes"
                );

                let mut iso_term_pp = VmIsolate::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(709)).with_memory_quota(quota_term),
                )
                .unwrap();
                if enable_jit {
                    iso_term_pp.set_jit_backend(Some(Box::new(IsoTestJitBackend::new())));
                }
                let seed_list = Term::List {
                    elements: (1..=64_u8).map(Term::SmallInteger).collect(),
                    tail: Box::new(Term::Nil),
                };
                let term_pp_out = iso_term_pp
                    .call_with_fuel("iso_probe", "plusplus_bomb", &[seed_list], 2_000_000)
                    .unwrap();
                assert_eq!(
                    term_pp_out,
                    IsolateOutcome::Terminated(IsolateExitReason::MemoryQuotaExceeded(Some(
                        IsolateQuotaKind::TotalBytes
                    ))),
                    "plusplus_bomb (jit={enable_jit}) under TerminateIsolate must halt with TotalBytes"
                );
            }

            // 2. `[P0-1b]` Dead `RefcBin` churn (`> 1.6 MiB` total allocated across 25 turns under
            //    `max_binary_bytes = 160 KiB`) stays below quota via pre-refusal shrinking full GC,
            //    while live `binary:copy`, `iolist_to_binary`, `term_to_binary`, and
            //    `crypto:strong_rand_bytes` are stopped cold at `max_binary_bytes`!
            {
                let audit = CborVecAuditSink::new();
                let quota = IsolateMemoryQuota {
                    max_total_bytes: 16 * 1024 * 1024,
                    max_binary_bytes: 160 * 1024,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let mut iso = VmIsolate::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(704))
                        .with_memory_quota(quota)
                        .with_io_realm(VirtualIoRealm::strict_pure())
                        .with_audit_sink(audit.clone()),
                )
                .unwrap();

                let churn_ok = iso
                    .call_with_fuel(
                        "iso_probe",
                        "churn_dead_bins",
                        &[etf_int(32_768), etf_int(25)],
                        500_000,
                    )
                    .unwrap();
                assert_eq!(
                    churn_ok,
                    IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(
                        erly_symbols::Atom::known("ok")
                    ))),
                    "dead RefcBin churn must succeed via pre-refusal shrinking full GC, got {churn_ok:?}"
                );
                assert!(
                    audit
                        .decode_records()
                        .unwrap()
                        .iter()
                        .all(|r| !matches!(r.event, AuditEvent::MemoryHardRefusal { .. })),
                    "provisional pre-GC check must NOT emit false MemoryHardRefusal when dead binaries are reclaimed"
                );

                // Live `binary:copy` accumulation (`10 * 32 KiB > 160 KiB`) -> `system_limit`!
                let bcopy_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "live_binary_copy",
                        &[etf_int(32_768), etf_int(10)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&bcopy_out),
                    "live binary:copy past max_binary_bytes must raise system_limit, got {bcopy_out:?}"
                );

                // Live `iolist_to_binary` (`20 * 16 KiB = 320 KiB > 160 KiB`) -> `system_limit`!
                let iolist_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "live_iolist_to_binary",
                        &[etf_int(16_384), etf_int(20)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&iolist_out),
                    "iolist_to_binary past max_binary_bytes must raise system_limit, got {iolist_out:?}"
                );

                // Live `term_to_binary` (`50_000` ints -> `~250 KiB > 160 KiB`) -> `system_limit`!
                let t2b_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "live_term_to_binary",
                        &[etf_int(50_000)],
                        1_000_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&t2b_out),
                    "term_to_binary past max_binary_bytes must raise system_limit, got {t2b_out:?}"
                );

                // Live `crypto:strong_rand_bytes(256 KiB > 160 KiB)` -> `system_limit`!
                let rand_out = iso
                    .call_with_fuel(
                        "iso_probe",
                        "live_strong_rand_bytes",
                        &[etf_int(256 * 1024)],
                        200_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&rand_out),
                    "crypto:strong_rand_bytes past max_binary_bytes must raise system_limit, got {rand_out:?}"
                );
            }

            // 3. `[P0-1c]` Exact ETS row word + off-heap binary accounting across single `insert`,
            //    batch `insert_new`, and `update_element`!
            {
                let base_tabs = snap.ets_table_count() as u32;
                let quota = IsolateMemoryQuota {
                    max_total_bytes: 16 * 1024 * 1024,
                    max_binary_bytes: 8 * 1024 * 1024,
                    max_ets_tables: base_tabs + 16,
                    max_ets_bytes: 64 * 1024,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                };
                let mut iso = VmIsolate::isolate_from_snapshot(
                    snap,
                    IsolateConfig::new(IsolateId(705)).with_memory_quota(quota),
                )
                .unwrap();

                let tup_ets = iso
                    .call_with_fuel(
                        "iso_probe",
                        "ets_insert_huge_tuple",
                        &[etf_int(12_000)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&tup_ets),
                    "single huge tuple ets:insert (> 64 KiB) must be refused at max_ets_bytes, got {tup_ets:?}"
                );

                let bin_ets = iso
                    .call_with_fuel(
                        "iso_probe",
                        "ets_insert_huge_bin",
                        &[etf_int(80_000)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&bin_ets),
                    "single off-heap binary ets:insert (> 64 KiB) must be refused at max_ets_bytes, got {bin_ets:?}"
                );

                let batch_ets = iso
                    .call_with_fuel(
                        "iso_probe",
                        "ets_insert_new_batch_bins",
                        &[etf_int(24_000), etf_int(4)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&batch_ets),
                    "batch ets:insert_new with shared off-heap binaries must enforce exact row bytes, got {batch_ets:?}"
                );

                let upd_ets = iso
                    .call_with_fuel(
                        "iso_probe",
                        "ets_update_element_huge_bin",
                        &[etf_int(80_000)],
                        500_000,
                    )
                    .unwrap();
                assert!(
                    is_system_limit(&upd_ets),
                    "ets:update_element with huge off-heap binary must enforce max_ets_bytes, got {upd_ets:?}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn egress_allowlist_blocks_sendmsg_ctrl_sendmmsg_fdopen_netns_unspecified_bind_and_unbound_listen()
{
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let snap = shared_boot_snapshot();
            let audit = CborVecAuditSink::new();
            let mut realm = VirtualIoRealm::strict_pure();
            realm.net = SocketProvider::EgressAllowlist {
                cidrs: vec![IpCidr::parse("93.184.216.34/32").unwrap()],
                allow_ports: vec![443],
                allow_loopback_bind: true,
                max_connects: 16,
            };
            let mut iso = VmIsolate::isolate_from_snapshot(
                snap,
                IsolateConfig::new(IsolateId(801))
                    .with_io_realm(realm)
                    .with_audit_sink(audit.clone()),
            )
            .unwrap();

            let err_eacces = IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("error")),
                Term::Atom(erly_symbols::Atom::known("eacces")),
            ])));

            // 1. `socket:sendmsg` with `ctrl => []` (`send_message_with_control_now`) to disallowed IP -> `{error, eacces}`!
            let sendmsg_res = iso
                .call_with_fuel(
                    "iso_probe",
                    "try_socket_sendmsg_ctrl_ipv4",
                    &[
                        Term::SmallInteger(10),
                        Term::SmallInteger(0),
                        Term::SmallInteger(0),
                        Term::SmallInteger(1),
                        etf_int(443),
                    ],
                    100_000,
                )
                .unwrap();
            assert_eq!(sendmsg_res, err_eacces);

            // 2. `prim_socket:nif_sendmmsg` to disallowed IP -> `{error, eacces}`!
            let sendmmsg_res = iso
                .call_with_fuel(
                    "iso_probe",
                    "try_socket_sendmmsg_ipv4",
                    &[
                        Term::SmallInteger(10),
                        Term::SmallInteger(0),
                        Term::SmallInteger(0),
                        Term::SmallInteger(1),
                        etf_int(443),
                    ],
                    100_000,
                )
                .unwrap();
            assert_eq!(sendmmsg_res, err_eacces);

            // 3. `gen_tcp:fdopen` inside isolate -> `{error, eacces}`!
            let fdopen_res = iso
                .call_with_fuel(
                    "iso_probe",
                    "try_gen_tcp_fdopen",
                    &[Term::SmallInteger(0)],
                    100_000,
                )
                .unwrap();
            assert_eq!(fdopen_res, err_eacces);

            // 4. `{netns, Path}` inside isolate -> `{error, eacces}`!
            let netns_res = iso
                .call_with_fuel(
                    "iso_probe",
                    "try_gen_tcp_netns_listen",
                    &[Term::Binary(b"/proc/self/ns/net".to_vec())],
                    100_000,
                )
                .unwrap();
            assert_eq!(netns_res, err_eacces);

            // 5. `0.0.0.0:0` unspecified bind under `allow_loopback_bind: true` -> `{error, eacces}`!
            let unspec_bind = iso
                .call_with_fuel(
                    "iso_probe",
                    "try_socket_bind_unspecified_zero",
                    &[],
                    100_000,
                )
                .unwrap();
            assert_eq!(unspec_bind, err_eacces);

            // 6. Unbound `socket:listen` & unbound classic `prim_inet:listen` -> `{error, eacces}`!
            let unbound_sock_listen = iso
                .call_with_fuel("iso_probe", "try_socket_unbound_listen", &[], 100_000)
                .unwrap();
            assert_eq!(unbound_sock_listen, err_eacces);

            let unbound_inet_listen = iso
                .call_with_fuel("iso_probe", "try_prim_inet_unbound_listen", &[], 100_000)
                .unwrap();
            assert_eq!(unbound_inet_listen, err_eacces);

            // 7. Explicit `127.0.0.1:0` loopback bind + listen STILL succeeds under `allow_loopback_bind: true`!
            let loopback_ok = iso
                .call_with_fuel("iso_probe", "try_loopback_bind_and_listen", &[], 100_000)
                .unwrap();
            assert_eq!(
                loopback_ok,
                IsolateOutcome::Completed(ExecOutcome::Value(Term::Atom(
                    erly_symbols::Atom::known("ok")
                )))
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn vm_isolate_builder_rejects_ed25519_signed_shadow_of_builder_beam_module() {
    use dreamvm_host_runtime::{VmIsolate, attach_signed_beam_envelope};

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

    let arith_beam = dreamvm_test_support::fixtures::fixture_bytes("arith");
    let mut iso = VmIsolate::builder()
        .isolate_config(
            IsolateConfig::new(IsolateId(612))
                .with_max_delta_atoms(4)
                .with_io_realm(realm)
                .with_audit_sink(audit.clone()),
        )
        .with_beam_module(arith_beam, "arith.beam")
        .build()
        .expect("build VmIsolate with host arith.beam");

    assert_eq!(
        iso.atoms().delta_len(),
        0,
        "host .with_beam_module must burn zero tenant delta atoms"
    );

    let sig = sign_beam_ed25519(&kp, "arith", arith_beam);
    let signed_shadow = attach_signed_beam_envelope(arith_beam, &sig);
    let shadow_res = iso
        .call_with_fuel(
            "erlang",
            "load_module",
            &[
                Term::Atom(erly_symbols::Atom::known("arith")),
                Term::Binary(signed_shadow),
            ],
            50_000,
        )
        .expect("call erlang:load_module");
    assert!(
        matches!(
            &shadow_res,
            IsolateOutcome::Completed(ExecOutcome::Value(Term::Tuple(elems)))
                if elems.first() == Some(&Term::Atom(erly_symbols::Atom::known("error")))
        ),
        "validly Ed25519-signed module must still fail to shadow builder-supplied arith.beam, got {shadow_res:?}"
    );
    let records = audit.decode_records().expect("decode audit records");
    assert!(
        records.iter().any(|r| matches!(
            &r.event,
            AuditEvent::CodeLoadRejected { module, reason }
                if module == "arith" && reason == "boot_module_shadow"
        )),
        "expected boot_module_shadow audit record, got {records:?}"
    );
}
