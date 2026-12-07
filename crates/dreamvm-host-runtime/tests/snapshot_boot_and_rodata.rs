//! Integration, fail-closed invariant, and release p50 cold-boot latency tests for boot
//! snapshots (`PrevalidatedBootImage`, `OldSpace::StaticBorrowed`, `.rodata` codegen, and
//! `VmIsolate::from_snapshot`).

#![cfg(all(feature = "beam-std", feature = "jit"))]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_code::Insn;
use dreamvm_core_word::{HeaderSubtag, HeaderWord, RawWord};
use dreamvm_host_runtime::SNAPSHOT_FORMAT_VERSION;
use dreamvm_host_runtime::core_vm::{
    AlignedBytes, AlignedInsns, AlignedWords, CodePath, CoreJitBackend, ExecOutcome,
    PrevalidatedBootImage, SnapshotCaptureError, SnapshotDecodeError, StaticActorOldSpec,
    StaticBootImageSpec, StaticModuleSpec, VmIsolate,
};
use dreamvm_test_toolchain::{OtpInstallation, OtpOracleOutcome, OtpOraclePool};
use erly_etf::Term;

fn etf_int(n: i64) -> Term {
    if let Ok(u) = u8::try_from(n) {
        Term::SmallInteger(u)
    } else if let Ok(i) = i32::try_from(n) {
        Term::Integer(i)
    } else {
        panic!("test integer out of i32 range: {n}");
    }
}

const SNAP_PROBE_ERL: &str = r#"
-module(snap_resident_probe).
-export([
    compute_expected/0,
    setup/0,
    server_loop/1,
    verify_after_restore/1,
    mutate_isolated_state/0,
    read_isolated_state/0,
    parse_old_binary_loop/1,
    parse_delayed_subbin_old/0,
    trigger_minor_and_full_gc/0,
    mint_ref_pair/0,
    sample_entropy/0,
    sample_resident_rand/0,
    resident_rand_seed/0,
    fast_entry/1
]).

compute_expected() ->
    Bin = binary:copy(<<"DREAM-SNAP-RODATA-PAYLOAD-">>, 5),
    <<Prefix:5/binary, "-", Kind:4/binary, "-", Rest/binary>> = Bin,
    {Prefix, Kind, byte_size(Rest)}.

setup() ->
    BigBin = binary:copy(<<"DREAM-SNAP-RODATA-PAYLOAD-">>, 5),
    Pattern = binary:compile_pattern([<<"SNAP">>, <<"PAYLOAD">>]),
    {ok, ReMp} = re:compile("RODATA-([A-Z]+)-", [caseless]),
    Cnt = counters:new(4, [write_concurrency]),
    ok = counters:add(Cnt, 1, 41),
    ok = counters:add(Cnt, 2, 100),
    Atm = atomics:new(4, [{signed, true}]),
    ok = atomics:put(Atm, 1, -777),
    persistent_term:put({snap_probe, config}, #{
        banner => BigBin,
        pattern => Pattern,
        regex => ReMp,
        counters => Cnt,
        atomics => Atm,
        tuple_lit => {v1, [10, 20, 30], <<"inline">>}
    }),
    application:set_env(kernel, snap_probe_marker, {ready, BigBin}),
    _Refs = [make_ref() || _ <- lists:seq(1, 50)],
    Parent = self(),
    Srv = spawn(fun() ->
        ets:new(snap_set_tab, [set, public, named_table]),
        ets:insert(snap_set_tab, {k1, BigBin, 12345}),
        ets:insert(snap_set_tab, {k2, #{nested => [1, 2, 3]}, 67890}),
        ets:new(snap_ord_tab, [ordered_set, public, named_table]),
        ets:insert(snap_ord_tab, {10, <<"ten">>}),
        ets:insert(snap_ord_tab, {20, BigBin}),
        put(srv_tag, {resident_dict, BigBin}),
        _WarmRand = rand:uniform(1000000000),
        Parent ! {srv_ready, self()},
        server_loop(#{calls => 0, bin => BigBin, cnt => Cnt, re => ReMp, pat => Pattern})
    end),
    register(snap_server, Srv),
    receive
        {srv_ready, Srv} -> ok
    after 2000 ->
        error(srv_start_timeout)
    end,
    %% Let snap_server park in WaitingRecv before snapshot capture.
    erlang:yield(),
    ok.

server_loop(State) ->
    receive
        {From, {ping, N}} ->
            Calls1 = maps:get(calls, State) + 1,
            Bin = maps:get(bin, State),
            Pat = maps:get(pat, State),
            Matches = length(binary:matches(Bin, Pat)),
            {resident_dict, DictBin} = get(srv_tag),
            Same = (DictBin =:= Bin),
            From ! {pong, Calls1, N * 2, Matches, Same},
            server_loop(State#{calls := Calls1});
        {From, get_bin} ->
            From ! {bin_reply, maps:get(bin, State)},
            server_loop(State);
        {From, force_full_gc} ->
            true = erlang:garbage_collect(),
            From ! {full_gc_done, self()},
            server_loop(State);
        {From, sample_rand} ->
            R = {
                rand:uniform(1000000000),
                rand:uniform(1000000000),
                rand:uniform(1000000000),
                rand:uniform(1000000000)
            },
            From ! {rand_sample, R},
            server_loop(State);
        {From, rand_seed} ->
            From ! {rand_seed, get(rand_seed)},
            server_loop(State)
    end.

verify_after_restore(Input) ->
    Cfg = persistent_term:get({snap_probe, config}),
    Banner = maps:get(banner, Cfg),
    <<Pfx:5/binary, "-", Mid:4/binary, "-", Tail/binary>> = Banner,
    Cnt = maps:get(counters, Cfg),
    C1 = counters:get(Cnt, 1),
    Atm = maps:get(atomics, Cfg),
    A1 = atomics:get(Atm, 1),
    ReMp = maps:get(regex, Cfg),
    {match, [Captured]} = re:run(Banner, ReMp, [{capture, all_but_first, binary}]),
    [{k1, EtsBin, 12345}] = ets:lookup(snap_set_tab, k1),
    10 = ets:first(snap_ord_tab),
    [{20, OrdBin}] = ets:lookup(snap_ord_tab, 20),
    {ok, {ready, EnvBin}} = application:get_env(kernel, snap_probe_marker),
    true = (Banner =:= EtsBin) andalso (Banner =:= OrdBin) andalso (Banner =:= EnvBin),
    snap_server ! {self(), {ping, Input}},
    Pong = receive
        {pong, Calls, Doubled, MatchCnt, true} -> {Calls, Doubled, MatchCnt}
    after 2000 ->
        error(snap_server_timeout)
    end,
    {Pfx, Mid, byte_size(Tail), C1, A1, Captured, Pong}.

mutate_isolated_state() ->
    Cfg = persistent_term:get({snap_probe, config}),
    Cnt = maps:get(counters, Cfg),
    ok = counters:add(Cnt, 1, 500),
    Atm = maps:get(atomics, Cfg),
    ok = atomics:put(Atm, 1, 9999),
    ets:insert(snap_set_tab, {k1, <<"mutated">>, 1}),
    {counters:get(Cnt, 1), atomics:get(Atm, 1)}.

read_isolated_state() ->
    Cfg = persistent_term:get({snap_probe, config}),
    Cnt = maps:get(counters, Cfg),
    Atm = maps:get(atomics, Cfg),
    [{k1, _, Num}] = ets:lookup(snap_set_tab, k1),
    {counters:get(Cnt, 1), atomics:get(Atm, 1), Num}.

parse_old_binary_loop(N) ->
    snap_server ! {self(), get_bin},
    Bin = receive
        {bin_reply, B} -> B
    after 2000 ->
        error(timeout)
    end,
    parse_loop(Bin, N, 0).

parse_loop(_Bin, 0, Acc) ->
    Acc;
parse_loop(Bin, N, Acc) ->
    <<"DREAM-", Tag:4/binary, "-RODATA-", Kind:7/binary, "-", Rest/binary>> = Bin,
    parse_loop(Bin, N - 1, Acc + byte_size(Tag) + byte_size(Kind) + byte_size(Rest)).

%% Exercises MatchLoc::Old delayed sub-binary optimization over a resident actor's StaticBorrowed OldSpace.
parse_delayed_subbin_old() ->
    Pid = whereis(snap_server),
    snap_server ! {self(), {ping, 3}},
    receive
        {pong, _, 6, 10, true} -> ok
    after 2000 ->
        error(timeout)
    end,
    is_pid(Pid).

trigger_minor_and_full_gc() ->
    Srv = whereis(snap_server),
    snap_server ! {self(), {ping, 11}},
    R1 = receive
        {pong, _, D1, _, true} -> D1
    after 2000 ->
        error(timeout)
    end,
    snap_server ! {self(), force_full_gc},
    receive
        {full_gc_done, Srv} -> ok
    after 2000 ->
        error(timeout)
    end,
    snap_server ! {self(), {ping, 12}},
    R2 = receive
        {pong, _, D2, _, true} -> D2
    after 2000 ->
        error(timeout)
    end,
    {R1, R2}.

mint_ref_pair() ->
    R1 = make_ref(),
    R2 = make_ref(),
    true = (R1 =/= R2),
    {R1, R2}.

sample_entropy() ->
    {crypto:strong_rand_bytes(32), rand:uniform(1000000000)}.

sample_resident_rand() ->
    snap_server ! {self(), sample_rand},
    receive
        {rand_sample, Tuple} -> Tuple
    after 2000 ->
        error(timeout)
    end.

resident_rand_seed() ->
    snap_server ! {self(), rand_seed},
    receive
        {rand_seed, Seed} -> Seed
    after 2000 ->
        error(timeout)
    end.

fast_entry(X) ->
    Cfg = persistent_term:get({snap_probe, config}),
    Cnt = maps:get(counters, Cfg),
    counters:get(Cnt, 1) + (X * 2).
"#;

struct TestJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

impl TestJitBackend {
    fn new() -> Self {
        Self {
            engine: dreamvm_core_jit::SharedJitEngine::new(false).expect("SharedJitEngine::new"),
        }
    }
}

impl CoreJitBackend for TestJitBackend {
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

/// Rebuild a `'static` [`StaticBootImageSpec`] from a snapshot's binary
/// serialization, reading only the envelope length from the generated
/// `boot_snapshot.rs` text.
///
/// This exercises `from_static_rodata` and the zero-copy `StaticBorrowed`
/// runtime paths over leaked `'static` slices. It does not compile the
/// emitted arrays or initializer; `dreamvm build` with `snapshot = true`
/// covers that end to end in the CLI acceptance tests. Module metadata comes
/// from the envelope, so the spec's per-module `meta_bytes` stay empty.
fn leak_static_spec_from_bytes_and_codegen(
    full_bytes: &[u8],
    rust_mod: &str,
) -> StaticBootImageSpec {
    let marker = "static ENVELOPE_BYTES: AlignedBytes<";
    let start = rust_mod.find(marker).expect("ENVELOPE_BYTES header") + marker.len();
    let end = rust_mod[start..].find('>').expect("closing >") + start;
    let env_len: usize = rust_mod[start..end].parse().expect("envelope byte length");

    let payload = &full_bytes[48..];
    let env_static: &'static [u8] = Box::leak(payload[..env_len].to_vec().into_boxed_slice());
    let mut pos = env_len;

    let read_u32 = |p: &mut usize| -> u32 {
        let s = &payload[*p..*p + 4];
        *p += 4;
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    };
    let read_u64 = |p: &mut usize| -> u64 {
        let s = &payload[*p..*p + 8];
        *p += 8;
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    };

    let lit_len = read_u32(&mut pos) as usize;
    let mut lit_vec = Vec::with_capacity(lit_len);
    for _ in 0..lit_len {
        lit_vec.push(RawWord(read_u64(&mut pos)));
    }
    let literal_words: &'static [RawWord] = Box::leak(lit_vec.into_boxed_slice());

    let mod_count = read_u32(&mut pos) as usize;
    let mut mods = Vec::with_capacity(mod_count);
    for _ in 0..mod_count {
        let mod_id = read_u32(&mut pos);
        let insn_len = read_u32(&mut pos) as usize;
        let mut iv = Vec::with_capacity(insn_len);
        for _ in 0..insn_len {
            iv.push(Insn(read_u64(&mut pos)));
        }
        let insns: &'static [Insn] = Box::leak(iv.into_boxed_slice());
        mods.push(StaticModuleSpec {
            mod_id,
            insns,
            meta_bytes: &[],
        });
    }
    let modules: &'static [StaticModuleSpec] = Box::leak(mods.into_boxed_slice());

    let actor_count = read_u32(&mut pos) as usize;
    let mut actors = Vec::with_capacity(actor_count);
    for actor_index in 0..actor_count {
        let w_len = read_u32(&mut pos) as usize;
        let mut wv = Vec::with_capacity(w_len);
        for _ in 0..w_len {
            wv.push(RawWord(read_u64(&mut pos)));
        }
        let old_words: &'static [RawWord] = Box::leak(wv.into_boxed_slice());
        actors.push(StaticActorOldSpec {
            actor_index,
            old_words,
        });
    }
    let actor_old_slices: &'static [StaticActorOldSpec] = Box::leak(actors.into_boxed_slice());

    let bin_count = read_u32(&mut pos) as usize;
    let mut bins = Vec::with_capacity(bin_count);
    for _ in 0..bin_count {
        let b_len = read_u32(&mut pos) as usize;
        let bs: &'static [u8] = Box::leak(payload[pos..pos + b_len].to_vec().into_boxed_slice());
        pos += b_len;
        bins.push(bs);
    }
    assert_eq!(pos, payload.len(), "all snapshot payload bytes consumed");
    let boot_bins: &'static [&'static [u8]] = Box::leak(bins.into_boxed_slice());

    StaticBootImageSpec {
        format_version: SNAPSHOT_FORMAT_VERSION,
        envelope_bytes: env_static,
        literal_words,
        modules,
        actor_old_slices,
        boot_bins,
    }
}

fn build_rodata_snapshot_fixture() -> &'static PrevalidatedBootImage {
    let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
    let compiled = oracle
        .compile_erl(SNAP_PROBE_ERL, Duration::from_secs(15))
        .expect("compile snap_resident_probe.erl");

    // Differential check against C-BEAM 29.1.2 first!
    let otp_expected = oracle
        .apply_etf(
            &[(&compiled.module, &compiled.bytes)],
            "snap_resident_probe",
            "compute_expected",
            &[],
            Duration::from_secs(10),
        )
        .expect("oracle compute_expected");
    let OtpOracleOutcome::Value(expected_etf) = otp_expected else {
        panic!("expected Value from C-BEAM oracle");
    };
    let expected_term = erly_etf::decode_with_prefix(&expected_etf).expect("decode oracle ETF");
    assert_eq!(
        expected_term,
        Term::Tuple(vec![
            Term::Binary(b"DREAM".to_vec()),
            Term::Binary(b"SNAP".to_vec()),
            Term::SmallInteger(119),
        ])
    );

    let otp = OtpInstallation::discover().expect("pinned OTP");
    let otp_cp = CodePath::from_dirs(otp.ebin_dirs().expect("OTP ebins"));
    let mut boot_vm = VmIsolate::with_config(dreamvm_host_runtime::core_vm::VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        ..dreamvm_host_runtime::core_vm::VmIsolateConfig::default()
    });
    boot_vm.configure_code_path(otp_cp.clone());
    boot_vm.ensure_kernel_io().expect("ensure_kernel_io");
    for mod_name in ["crypto", "rand"] {
        if let Ok(atom) = erly_symbols::Atom::from_utf8(mod_name.as_bytes())
            && let Ok(Some(res)) = otp_cp.resolve_module(&atom)
        {
            boot_vm
                .load_bytes(&res.bytes, &format!("{mod_name}.beam"))
                .expect("preload entropy module");
        }
    }
    boot_vm
        .load_bytes(&compiled.bytes, "snap_resident_probe.beam")
        .expect("load snap_resident_probe");
    let setup_out = boot_vm
        .run_scheduled_etf("snap_resident_probe", "setup", &[])
        .expect("run setup/0");
    assert_eq!(
        setup_out,
        ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("ok")))
    );

    let seed_before = boot_vm
        .run_scheduled_etf("snap_resident_probe", "resident_rand_seed", &[])
        .expect("resident_rand_seed before capture");
    assert!(
        matches!(&seed_before, ExecOutcome::Value(Term::Tuple(_))),
        "snap_server seeded rand during setup: {seed_before:?}"
    );
    let captured = boot_vm
        .capture_snapshot_before_listen()
        .expect("capture_snapshot_before_listen must succeed");
    // Capture leaves the image without the resident process's `rand_seed`,
    // but the source process still sees its own seed afterwards.
    assert_eq!(
        boot_vm
            .run_scheduled_etf("snap_resident_probe", "resident_rand_seed", &[])
            .expect("resident_rand_seed after capture"),
        seed_before,
        "capture must not change what a source process observes"
    );

    let rust_mod = captured.emit_rust_rodata_module("dreamvm_cli::__snapshot_rt");
    assert!(
        rust_mod.contains("#![forbid(unsafe_code)]")
            && rust_mod.contains("AlignedWords")
            && rust_mod.contains("AlignedInsns")
            && rust_mod.contains("pub static BOOT_SNAPSHOT"),
        "generated boot_snapshot.rs missing expected constructs"
    );

    static ALIGN64_WORDS: AlignedWords<4> =
        AlignedWords([RawWord::NIL, RawWord::NIL, RawWord::NIL, RawWord::NIL]);
    static ALIGN64_INSNS: AlignedInsns<2> = AlignedInsns([Insn(0), Insn(0)]);
    static ALIGN64_BYTES: AlignedBytes<8> = AlignedBytes([0u8; 8]);
    assert_eq!((&raw const ALIGN64_WORDS as usize) % 64, 0);
    assert_eq!((&raw const ALIGN64_INSNS as usize) % 64, 0);
    assert_eq!((&raw const ALIGN64_BYTES as usize) % 64, 0);

    let raw_bytes = captured.to_bytes();
    // The binary-decoded image is a restore source of its own: restore it and
    // check the same resident state the static image is checked for below.
    let decoded_from_bytes =
        PrevalidatedBootImage::from_bytes(&raw_bytes).expect("PrevalidatedBootImage::from_bytes");
    assert_eq!(
        decoded_from_bytes.frozen_atom_count(),
        captured.frozen_atom_count()
    );
    assert_eq!(decoded_from_bytes.actor_count(), captured.actor_count());
    assert!(!decoded_from_bytes.is_static_rodata());
    let mut decoded_vm =
        VmIsolate::from_snapshot(&decoded_from_bytes).expect("restore the binary-decoded image");
    assert_eq!(
        decoded_vm
            .run_scheduled_etf("snap_resident_probe", "verify_after_restore", &[etf_int(5)])
            .expect("verify_after_restore on the binary-decoded image"),
        verify_after_restore_expected(5)
    );

    let spec = leak_static_spec_from_bytes_and_codegen(&raw_bytes, &rust_mod);
    let rodata_img =
        PrevalidatedBootImage::from_static_rodata(spec).expect("from_static_rodata must succeed");
    assert!(rodata_img.is_static_rodata());
    Box::leak(Box::new(rodata_img))
}

/// The tuple `verify_after_restore(N)` returns from a fresh restore of the
/// fixture image.
fn verify_after_restore_expected(n: i64) -> ExecOutcome {
    ExecOutcome::Value(Term::Tuple(vec![
        Term::Binary(b"DREAM".to_vec()),
        Term::Binary(b"SNAP".to_vec()),
        etf_int(119),
        etf_int(41),
        etf_int(-777),
        Term::Binary(b"PAYLOAD".to_vec()),
        Term::Tuple(vec![etf_int(1), etf_int(n * 2), etf_int(10)]),
    ]))
}

#[test]
fn snapshot_rodata_and_bytes_roundtrip_with_resident_actors_ets_pt_and_cold_handles() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let image = build_rodata_snapshot_fixture();
            assert!(image.min_next_ref_id() >= 50);

            let mut vm1 = VmIsolate::from_snapshot(image).expect("restore vm1");
            let mut vm2 = VmIsolate::from_snapshot(image).expect("restore vm2");
            let mut vm_jit = VmIsolate::from_snapshot(image).expect("restore vm_jit");
            vm_jit.set_jit_backend(Some(Box::new(TestJitBackend::new())));

            // 1. Verify resident `snap_server` starts on `OldSpace::StaticBorrowed` (`is_read_only() == true`).
            let srv_atom = vm1.atoms().lookup("snap_server").expect("snap_server atom");
            let srv_pid = vm1.dir().whereis_name(srv_atom).expect("snap_server pid");
            let (sched_home, _, slot_idx) = srv_pid.as_pid().expect("valid local pid");
            {
                let sim = vm1.sim_cluster_ref().expect("single scheduler cluster");
                let actor = sim.shards[sched_home as usize].slots[slot_idx as usize]
                    .as_ref()
                    .expect("resident snap_server slot");
                assert!(
                    matches!(
                        actor.exec.heap.old,
                        dreamvm_core_heap::region::OldSpace::StaticBorrowed(_)
                    ),
                    "resident actor SPACE_OLD must start as zero-copy StaticBorrowed"
                );
            }

            // 2. Verify full semantic continuity across persistent_term, ETS, app_env, counters,
            //    atomics, compiled regex, compiled binary pattern, and resident snap_server!
            for (vm_ref, n) in [(&mut vm1, 7_i64), (&mut vm2, 9_i64), (&mut vm_jit, 21_i64)] {
                let out = vm_ref
                    .run_scheduled_etf("snap_resident_probe", "verify_after_restore", &[etf_int(n)])
                    .expect("verify_after_restore");
                assert_eq!(out, verify_after_restore_expected(n));
            }

            // 3. Verify resident `snap_server` STILL has `OldSpace::StaticBorrowed` after read-only
            //    BIFs (`binary:matches`, `get(srv_tag)`) and 1st message turn!
            {
                let sim = vm1.sim_cluster_ref().expect("sim");
                let actor = sim.shards[sched_home as usize].slots[slot_idx as usize]
                    .as_ref()
                    .unwrap();
                assert!(
                    matches!(
                        actor.exec.heap.old,
                        dreamvm_core_heap::region::OldSpace::StaticBorrowed(_)
                    ),
                    "1st turn read-only BIFs must NOT eagerly clone StaticBorrowed OldSpace"
                );
            }

            // 4. Verify mutating ETS, counters, and atomics in `vm1` leaves `vm2` completely untouched!
            let m_out = vm1
                .run_scheduled_etf("snap_resident_probe", "mutate_isolated_state", &[])
                .expect("mutate vm1");
            assert_eq!(
                m_out,
                ExecOutcome::Value(Term::Tuple(vec![etf_int(541), etf_int(9999),]))
            );
            let r_out = vm2
                .run_scheduled_etf("snap_resident_probe", "read_isolated_state", &[])
                .expect("read vm2");
            assert_eq!(
                r_out,
                ExecOutcome::Value(Term::Tuple(vec![
                    etf_int(41),
                    etf_int(-777),
                    etf_int(12345),
                ]))
            );

            // 5. Verify Cranelift JIT inline bitstring matching (`2,500` iterations past JIT warmup)
            //    and Minor + Full GC promotion over `StaticBorrowed` `OldSpace`!
            let jit_loop = vm_jit
                .run_scheduled_etf(
                    "snap_resident_probe",
                    "parse_old_binary_loop",
                    &[etf_int(2_500)],
                )
                .expect("JIT parse_old_binary_loop");
            assert_eq!(jit_loop, ExecOutcome::Value(etf_int(2_500 * 115)));

            let delayed = vm_jit
                .run_scheduled_etf("snap_resident_probe", "parse_delayed_subbin_old", &[])
                .expect("JIT parse_delayed_subbin_old");
            assert_eq!(
                delayed,
                ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("true")))
            );

            let gc_out = vm1
                .run_scheduled_etf("snap_resident_probe", "trigger_minor_and_full_gc", &[])
                .expect("trigger_minor_and_full_gc");
            assert_eq!(
                gc_out,
                ExecOutcome::Value(Term::Tuple(vec![
                    Term::SmallInteger(22),
                    Term::SmallInteger(24),
                ]))
            );
            {
                let sim = vm1.sim_cluster_ref().expect("sim");
                let actor = sim.shards[sched_home as usize].slots[slot_idx as usize]
                    .as_ref()
                    .unwrap();
                assert!(
                    matches!(
                        actor.exec.heap.old,
                        dreamvm_core_heap::region::OldSpace::Owned(_)
                    ),
                    "Full GC on snap_server promotes StaticBorrowed into Owned(ProcWordVec)"
                );
            }

            // 6. Restored VMs mint distinct references and draw independent entropy.
            //    The reference counter is process-wide, so this in-process test
            //    cannot show the restore advancing it past the image watermark;
            //    `advance_ref_id_past` has its own unit tests in the word crate.
            let ref_out = vm1
                .run_scheduled_etf("snap_resident_probe", "mint_ref_pair", &[])
                .expect("mint_ref_pair");
            if let ExecOutcome::Value(Term::Tuple(ref elems)) = ref_out {
                assert_eq!(elems.len(), 2);
                assert_ne!(elems[0], elems[1]);
            } else {
                panic!("unexpected mint_ref_pair output: {ref_out:?}");
            }

            // `sample_entropy/0` returns `{StrongRandomBytes, UniformInteger}`;
            // compare the strong random bytes on their own.
            let strong_bytes = |vm: &mut VmIsolate| -> Vec<u8> {
                let out = vm
                    .run_scheduled_etf("snap_resident_probe", "sample_entropy", &[])
                    .expect("sample_entropy");
                match &out {
                    ExecOutcome::Value(Term::Tuple(parts)) => match parts.as_slice() {
                        [
                            Term::Binary(strong),
                            Term::SmallInteger(_) | Term::Integer(_),
                        ] => strong.clone(),
                        _ => panic!("unexpected sample_entropy result: {out:?}"),
                    },
                    _ => panic!("unexpected sample_entropy outcome: {out:?}"),
                }
            };
            let strong1 = strong_bytes(&mut vm1);
            let strong2 = strong_bytes(&mut vm2);
            assert_eq!(strong1.len(), 32);
            assert_eq!(strong2.len(), 32);
            assert_ne!(
                strong1, strong2,
                "cloned VMs restored from the same snapshot must draw independent strong random bytes"
            );

            // 7. Verify resident `snap_server` (which called `rand:uniform/1` pre-snapshot!)
            //    had its cached `'rand_seed'` stripped at snapshot capture so two restored VMs
            //    reseed independent PRNG state inside the resident process!
            let resident_rand = |vm: &mut VmIsolate| -> Vec<Term> {
                let out = vm
                    .run_scheduled_etf("snap_resident_probe", "sample_resident_rand", &[])
                    .expect("sample_resident_rand");
                match &out {
                    ExecOutcome::Value(Term::Tuple(draws))
                        if draws.len() == 4
                            && draws
                                .iter()
                                .all(|d| matches!(d, Term::SmallInteger(_) | Term::Integer(_))) =>
                    {
                        draws.clone()
                    }
                    _ => panic!("sample_resident_rand must return four integers: {out:?}"),
                }
            };
            let res_rand1 = resident_rand(&mut vm1);
            let res_rand2 = resident_rand(&mut vm2);
            assert_ne!(
                res_rand1, res_rand2,
                "resident process that called rand:uniform/1 pre-snapshot must NOT replay identical rand sequence across clones"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

struct UnserializableOpaqueState(#[allow(dead_code)] u64);

#[test]
fn snapshot_capture_and_decode_fail_closed_invariants() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let oracle = OtpOraclePool::global().expect("oracle");
            let io_erl = r#"
-module(snap_fail_io).
-export([open_raw_file_resident/1, open_ram_port_resident/0, park_loop/1]).
open_raw_file_resident(Path) ->
    Parent = self(),
    Pid = spawn(fun() ->
        {ok, Fd} = file:open(Path, [raw, read, binary]),
        Parent ! {io_ready, self()},
        park_loop(Fd)
    end),
    register(raw_file_holder, Pid),
    receive {io_ready, Pid} -> ok after 2000 -> error(timeout) end,
    erlang:yield(),
    ok.
open_ram_port_resident() ->
    Parent = self(),
    Pid = spawn(fun() ->
        {ok, Fd} = file:open(<<"hello">>, [ram, read, write]),
        Parent ! {io_ready, self()},
        park_loop(Fd)
    end),
    register(ram_holder, Pid),
    receive {io_ready, Pid} -> ok after 2000 -> error(timeout) end,
    erlang:yield(),
    ok.
park_loop(State) ->
    receive
        stop -> State
    end.
"#;
            let compiled = oracle
                .compile_erl(io_erl, Duration::from_secs(10))
                .expect("compile snap_fail_io");
            let otp = OtpInstallation::discover().expect("otp");

            // 1a. Open raw host file handle before `before_listen` -> `ExternalIoOpenBeforeSnapshot` (`open_files >= 1`)!
            {
                let tmp = tempfile::tempdir().expect("tempdir");
                let probe_path = tmp.path().join("probe.txt");
                std::fs::write(&probe_path, b"probe-bytes").unwrap();
                let mut vm = VmIsolate::new();
                vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().unwrap()));
                vm.ensure_kernel_io().unwrap();
                vm.load_bytes(&compiled.bytes, "snap_fail_io.beam").unwrap();
                vm.run_scheduled_etf(
                    "snap_fail_io",
                    "open_raw_file_resident",
                    &[Term::Binary(
                        probe_path.to_string_lossy().as_bytes().to_vec(),
                    )],
                )
                .unwrap();
                let err = vm
                    .capture_snapshot_before_listen()
                    .expect_err("open raw file handle must fail snapshot capture closed");
                assert!(
                    matches!(
                        err,
                        SnapshotCaptureError::ExternalIoOpenBeforeSnapshot { open_files, .. } if open_files >= 1
                    ),
                    "expected ExternalIoOpenBeforeSnapshot(open_files >= 1), got {err:?}"
                );
            }

            // 1b. Open port before `before_listen` -> `ExternalIoOpenBeforeSnapshot` (`open_ports >= 1`)!
            {
                let mut vm = VmIsolate::new();
                vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().unwrap()));
                vm.ensure_kernel_io().unwrap();
                vm.load_bytes(&compiled.bytes, "snap_fail_io.beam").unwrap();
                vm.run_scheduled_etf("snap_fail_io", "open_ram_port_resident", &[])
                    .unwrap();
                let err = vm
                    .capture_snapshot_before_listen()
                    .expect_err("open port must fail snapshot capture closed");
                assert!(
                    matches!(
                        err,
                        SnapshotCaptureError::ExternalIoOpenBeforeSnapshot { open_ports, .. } if open_ports >= 1
                    ),
                    "expected ExternalIoOpenBeforeSnapshot(open_ports >= 1), got {err:?}"
                );
            }

            // 2. Unserializable opaque `ColdEntry::Resource` on a resident actor's heap ->
            //    `UnsupportedLiveResource` naming `"UnserializableOpaqueState"` and owning `<0.N.0>` PID!
            {
                let mut vm = VmIsolate::new();
                vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().unwrap()));
                vm.ensure_kernel_io().unwrap();
                vm.load_bytes(&compiled.bytes, "snap_fail_io.beam").unwrap();
                let pid = vm.spawn_background_beam_mfa(
                    "snap_fail_io",
                    "park_loop",
                    &[Term::Atom(erly_symbols::Atom::known("idle"))],
                );
                let (sched_home, _, slot_idx) = pid.as_pid().unwrap();
                let (cref, res_holder) = vm
                    .code_server()
                    .resources
                    .alloc_resource_arc(Arc::new(UnserializableOpaqueState(42)), None);
                {
                    let sim = vm.sim_cluster_mut().unwrap();
                    let shard = &mut sim.shards[sched_home as usize];
                    shard.drain_spawns_and_signals();
                    let actor = shard.slots[slot_idx as usize].as_mut().unwrap();
                    let (w, _) = actor
                        .exec
                        .heap
                        .with_heap_mut(|h| {
                            dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(h, &cref)
                        })
                        .unwrap();
                    actor
                        .exec
                        .heap
                        .process_dict_vec_mut()
                        .push((RawWord::small(1), w));
                }
                drop((cref, res_holder));
                let err = vm
                    .capture_snapshot_before_listen()
                    .expect_err("unserializable live ColdResource must fail closed");
                match err {
                    SnapshotCaptureError::UnsupportedLiveResource {
                        type_name, owner, ..
                    } => {
                        assert!(
                            type_name.contains("UnserializableOpaqueState"),
                            "expected UnserializableOpaqueState, got {type_name:?}"
                        );
                        assert!(
                            owner.contains(&format!("<0.{slot_idx}.")),
                            "diagnostic must identify owning PID, got {owner:?}"
                        );
                    }
                    other => panic!("expected UnsupportedLiveResource, got {other:?}"),
                }
            }

            // 3. Corrupted magic, tampered SHA-256, and forged `HDR_MATCH_CTX` in `SPACE_OLD` -> rejected!
            let image = build_rodata_snapshot_fixture();
            let mut bytes = image.to_bytes();
            // A preface shorter than its fixed length and a full-length
            // preface with the wrong magic are both rejected as bad magic.
            assert!(matches!(
                PrevalidatedBootImage::from_bytes(b"BAD_MAGIC_BYTES!"),
                Err(SnapshotDecodeError::BadMagic)
            ));
            let mut wrong_magic = image.to_bytes();
            wrong_magic[0] ^= 0xFF;
            assert!(matches!(
                PrevalidatedBootImage::from_bytes(&wrong_magic),
                Err(SnapshotDecodeError::BadMagic)
            ));
            let mut old_version = image.to_bytes();
            old_version[12..16].copy_from_slice(&(SNAPSHOT_FORMAT_VERSION - 1).to_le_bytes());
            assert!(matches!(
                PrevalidatedBootImage::from_bytes(&old_version),
                Err(SnapshotDecodeError::UnsupportedVersion { found, expected })
                    if found == SNAPSHOT_FORMAT_VERSION - 1 && expected == SNAPSHOT_FORMAT_VERSION
            ));
            let last = bytes.len() - 1;
            bytes[last] ^= 0xFF;
            assert!(matches!(
                PrevalidatedBootImage::from_bytes(&bytes),
                Err(SnapshotDecodeError::DigestMismatch)
            ));

            let good_bytes = image.to_bytes();
            let rust_mod = image.emit_rust_rodata_module("dreamvm_cli::__snapshot_rt");
            let mut bad_spec = leak_static_spec_from_bytes_and_codegen(&good_bytes, &rust_mod);
            let forged_hdr = RawWord(HeaderWord::new(HeaderSubtag::MatchCtx, 0, 5).0);
            let forged_slice: &'static [RawWord] = Box::leak(Box::new([
                forged_hdr,
                RawWord::NIL,
                RawWord(0),
                RawWord(0),
                RawWord(0),
                RawWord(0),
            ]));
            let mut patched_actors = bad_spec.actor_old_slices.to_vec();
            patched_actors[0].old_words = forged_slice;
            bad_spec.actor_old_slices = Box::leak(patched_actors.into_boxed_slice());
            let err = PrevalidatedBootImage::from_static_rodata(bad_spec)
                .expect_err("forged HDR_MATCH_CTX in SPACE_OLD must fail validation");
            assert!(
                matches!(
                    err,
                    SnapshotDecodeError::InvalidOldSpaceSlice {
                        actor_index: 0,
                        word_idx: 0
                    }
                ),
                "expected InvalidOldSpaceSlice, got {err:?}"
            );

            // A repeated descriptor is ambiguous ownership even when each copy
            // is itself valid: neither the later slice nor the earlier one may win.
            let mut duplicate_actor = leak_static_spec_from_bytes_and_codegen(&good_bytes, &rust_mod);
            let mut actors = duplicate_actor.actor_old_slices.to_vec();
            actors.push(actors[0]);
            duplicate_actor.actor_old_slices = Box::leak(actors.into_boxed_slice());
            let err = PrevalidatedBootImage::from_static_rodata(duplicate_actor)
                .expect_err("a repeated actor descriptor must be rejected");
            assert!(
                matches!(&err, SnapshotDecodeError::CorruptPayload(reason)
                    if reason.contains("duplicate static old_words for actor #0")),
                "{err:?}"
            );
            let mut duplicate_module = leak_static_spec_from_bytes_and_codegen(&good_bytes, &rust_mod);
            let mut modules = duplicate_module.modules.to_vec();
            modules.push(modules[0]);
            duplicate_module.modules = Box::leak(modules.into_boxed_slice());
            let err = PrevalidatedBootImage::from_static_rodata(duplicate_module)
                .expect_err("a repeated module descriptor must be rejected");
            assert!(
                matches!(&err, SnapshotDecodeError::CorruptPayload(reason)
                    if reason.contains("duplicate static insns for mod_id=")),
                "{err:?}"
            );

            // 4. `[P2-4]` Oversized collection counts (`atom_len = u32::MAX`, `max_mod_id = u32::MAX`,
            //    `export_ics_len = u32::MAX`, `fjs_len = u32::MAX`) with recomputed valid SHA-256
            //    must fail immediately with `SnapshotDecodeError::CorruptPayload` without OOM!
            let reseal_sha256 = |mut buf: Vec<u8>| -> Vec<u8> {
                use sha2::{Digest as _, Sha256};
                let digest = Sha256::digest(&buf[48..]);
                buf[16..48].copy_from_slice(&digest);
                buf
            };

            // Payload layout at `48..`:
            // `[min_next_ref_id: 8][min_next_unique: 8][min_elapsed_monotonic_ns: 8][kernel_io_ready: 1][unicode_stdio: 1][epoch: 8][max_mod_id: 4][atom_len: 4]`
            for bad_mono in [0u64, (i64::MAX as u64 / 2) + 1] {
                let mut bad = good_bytes.clone();
                bad[48 + 16..48 + 24].copy_from_slice(&bad_mono.to_le_bytes());
                let bad = reseal_sha256(bad);
                assert!(
                    matches!(
                        PrevalidatedBootImage::from_bytes(&bad),
                        Err(SnapshotDecodeError::CorruptPayload(_))
                    ),
                    "min_elapsed_monotonic_ns = {bad_mono} must fail immediately with CorruptPayload"
                );
            }
            {
                let mut bad_max_mod = good_bytes.clone();
                bad_max_mod[48 + 34..48 + 38].copy_from_slice(&u32::MAX.to_le_bytes());
                let bad_max_mod = reseal_sha256(bad_max_mod);
                assert!(
                    matches!(
                        PrevalidatedBootImage::from_bytes(&bad_max_mod),
                        Err(SnapshotDecodeError::CorruptPayload(_))
                    ),
                    "max_mod_id = u32::MAX must fail immediately with CorruptPayload"
                );
            }
            {
                let mut bad_atom_len = good_bytes.clone();
                bad_atom_len[48 + 38..48 + 42].copy_from_slice(&u32::MAX.to_le_bytes());
                let bad_atom_len = reseal_sha256(bad_atom_len);
                assert!(
                    matches!(
                        PrevalidatedBootImage::from_bytes(&bad_atom_len),
                        Err(SnapshotDecodeError::CorruptPayload(_))
                    ),
                    "atom_len = u32::MAX must fail immediately with CorruptPayload"
                );
            }
            {
                // Locate the first `SNAP_MOD_MAGIC` (`b"DRMCMOD3"`) inside `good_bytes` and corrupt
                // `root_lits_len` (`u32::MAX`) AND `fjs_len` (`u32::MAX` near module meta end)!
                let magic = b"DRMCMOD3";
                let mod_pos = good_bytes
                    .windows(magic.len())
                    .position(|w| w == magic)
                    .expect("locate DRMCMOD3 module meta header");
                // `[magic: 8][name_atom: 4][flags: 1][on_load: 1 or 5][lit_block: 1 or 5][root_lits_len: 4]`
                let mut p = mod_pos + 8 + 4 + 1;
                p += if good_bytes[p] != 0 { 5 } else { 1 };
                p += if good_bytes[p] != 0 { 5 } else { 1 };
                let mut bad_mod_meta = good_bytes.clone();
                bad_mod_meta[p..p + 4].copy_from_slice(&u32::MAX.to_le_bytes());
                let bad_mod_meta = reseal_sha256(bad_mod_meta);
                assert!(
                    matches!(
                        PrevalidatedBootImage::from_bytes(&bad_mod_meta),
                        Err(SnapshotDecodeError::CorruptPayload(_))
                    ),
                    "oversized module meta root_lits_len must fail with CorruptPayload"
                );

                // Also corrupt `fjs_len` (located 8 bytes before the end of the first module's `meta_bytes`!
                // Note `meta_bytes` is preceded by its 4-byte length right before `mod_pos`!).
                let meta_len = u32::from_le_bytes([
                    good_bytes[mod_pos - 4],
                    good_bytes[mod_pos - 3],
                    good_bytes[mod_pos - 2],
                    good_bytes[mod_pos - 1],
                ]) as usize;
                let fjs_pos = mod_pos + meta_len - 12; // `[fjs_len: 4][ic_count: 4][x_regs_needed: 4]`
                let mut bad_fjs = good_bytes.clone();
                bad_fjs[fjs_pos..fjs_pos + 4].copy_from_slice(&u32::MAX.to_le_bytes());
                let bad_fjs = reseal_sha256(bad_fjs);
                assert!(
                    matches!(
                        PrevalidatedBootImage::from_bytes(&bad_fjs),
                        Err(SnapshotDecodeError::CorruptPayload(_))
                    ),
                    "fjs_len > funcs_len must fail with CorruptPayload"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn snapshot_restore_to_eval_p50_latency_under_200_microseconds_in_release() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let image = build_rodata_snapshot_fixture();

            // Warm instruction/page caches.
            for _ in 0..20 {
                let mut vm = VmIsolate::from_snapshot(image).expect("warmup restore");
                let out = vm
                    .run_scheduled_etf(
                        "snap_resident_probe",
                        "fast_entry",
                        &[Term::SmallInteger(21)],
                    )
                    .expect("warmup fast_entry");
                assert_eq!(out, ExecOutcome::Value(Term::SmallInteger(83)));
            }

            let mut samples_ns = Vec::with_capacity(100);
            for _ in 0..100 {
                let t0 = Instant::now();
                let mut vm = VmIsolate::from_snapshot(image).expect("timed restore");
                let out = vm
                    .run_scheduled_etf(
                        "snap_resident_probe",
                        "fast_entry",
                        &[Term::SmallInteger(21)],
                    )
                    .expect("timed fast_entry");
                let elapsed = t0.elapsed();
                assert_eq!(out, ExecOutcome::Value(Term::SmallInteger(83)));
                samples_ns.push(elapsed.as_nanos() as u64);
            }
            samples_ns.sort_unstable();
            let min_us = samples_ns[0] as f64 / 1_000.0;
            let p50_us = samples_ns[samples_ns.len() / 2] as f64 / 1_000.0;
            let p95_us = samples_ns[(samples_ns.len() * 95) / 100] as f64 / 1_000.0;
            eprintln!(
                "VmIsolate::from_snapshot -> fast_entry/1 latency (n=100): min={min_us:.1} us, p50={p50_us:.1} us, p95={p95_us:.1} us"
            );

            if cfg!(not(debug_assertions)) {
                assert!(
                    p50_us < 200.0,
                    "release p50 VmIsolate::from_snapshot -> eval latency ({p50_us:.1} us) exceeded 200 us target"
                );
            } else {
                assert!(
                    p50_us < 50_000.0,
                    "debug p50 VmIsolate::from_snapshot -> eval latency ({p50_us:.1} us) exceeded sanity bound"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

const LOGGER_PROBE_ERL: &str = r#"
-module(snap_logger_probe).
-export([setup/0, logger/0]).

setup() ->
    Sink = spawn(fun loop/0),
    true = register(snap_logger_sink, Sink),
    _ = erlang:system_flag(system_logger, Sink),
    ok.

logger() -> {erlang:system_info(system_logger), whereis(snap_logger_sink)}.

loop() -> receive _ -> loop() end.
"#;

/// A boot that sets `system_flag(system_logger, Pid)`, as kernel's `logger_proxy`
/// does, reads the same process back after a restore from its serialized boot
/// image as it did before the capture.
#[test]
fn snapshot_restore_keeps_the_system_logger_setting() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
            let compiled = oracle
                .compile_erl(LOGGER_PROBE_ERL, Duration::from_secs(15))
                .expect("compile snap_logger_probe.erl");
            let mut boot_vm =
                VmIsolate::with_config(dreamvm_host_runtime::core_vm::VmIsolateConfig {
                    schedulers: 1,
                    multi_threaded: false,
                    ..dreamvm_host_runtime::core_vm::VmIsolateConfig::default()
                });
            boot_vm
                .load_bytes(&compiled.bytes, "snap_logger_probe.beam")
                .expect("load snap_logger_probe");
            assert_eq!(
                boot_vm
                    .run_scheduled_etf("snap_logger_probe", "setup", &[])
                    .expect("run setup/0"),
                ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("ok")))
            );
            let before = boot_vm
                .run_scheduled_etf("snap_logger_probe", "logger", &[])
                .expect("run logger/0 before capture");
            let ExecOutcome::Value(Term::Tuple(ref pair)) = before else {
                panic!("logger/0 must return a pair: {before:?}");
            };
            assert_eq!(pair[0], pair[1], "the boot stores its sink: {before:?}");

            let bytes = boot_vm
                .capture_snapshot_before_listen()
                .expect("capture_snapshot_before_listen")
                .to_bytes();
            let image = PrevalidatedBootImage::from_bytes(&bytes).expect("decode boot image");
            let mut restored = VmIsolate::from_snapshot(&image).expect("restore");
            let after = restored
                .run_scheduled_etf("snap_logger_probe", "logger", &[])
                .expect("run logger/0 after restore");
            assert_eq!(
                after, before,
                "a cached boot keeps the system_logger setting"
            );
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread");
}

const MONO_AND_LIMIT_PROBE_ERL: &str = r#"
-module(snap_mono_limit_probe).
-export([start_timer_and_read_mono/0, read_mono/0, timer_alive/0, alloc_big_binary/1]).

start_timer_and_read_mono() ->
    P = spawn(fun() ->
        receive
            after 1000 -> ok
        end
    end),
    true = register(snap_mono_timer, P),
    erlang:monotonic_time(nanosecond).

read_mono() ->
    erlang:monotonic_time(nanosecond).

timer_alive() ->
    is_pid(whereis(snap_mono_timer)) andalso is_process_alive(whereis(snap_mono_timer)).

alloc_big_binary(N) ->
    byte_size(binary:copy(<<1>>, N)).
"#;

#[test]
fn snapshot_restore_advances_monotonic_watermark_and_enforces_max_memory() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
            let compiled = oracle
                .compile_erl(MONO_AND_LIMIT_PROBE_ERL, Duration::from_secs(15))
                .expect("compile snap_mono_limit_probe.erl");

            let mut boot_vm =
                VmIsolate::with_config(dreamvm_host_runtime::core_vm::VmIsolateConfig {
                    schedulers: 1,
                    multi_threaded: false,
                    ..dreamvm_host_runtime::core_vm::VmIsolateConfig::default()
                });
            boot_vm
                .load_bytes(&compiled.bytes, "snap_mono_limit_probe.beam")
                .expect("load probe");
            let decode_i128 = |out: ExecOutcome| -> i128 {
                match out {
                    ExecOutcome::Value(Term::SmallInteger(v)) => i128::from(v),
                    ExecOutcome::Value(Term::Integer(v)) => i128::from(v),
                    ExecOutcome::Value(Term::BigInt(ref b)) => {
                        let mut mag = 0u128;
                        for (i, &byte) in b.digits.iter().enumerate() {
                            mag |= u128::from(byte) << (i * 8);
                        }
                        match b.sign {
                            erly_etf::Sign::Positive => mag as i128,
                            erly_etf::Sign::Negative => -(mag as i128),
                        }
                    }
                    other => panic!("expected integer monotonic_time, got {other:?}"),
                }
            };

            let before_mono = decode_i128(
                boot_vm
                    .run_scheduled_etf("snap_mono_limit_probe", "start_timer_and_read_mono", &[])
                    .expect("start_timer_and_read_mono"),
            );

            let captured = boot_vm
                .capture_snapshot_before_listen()
                .expect("capture snapshot");
            let bytes = captured.to_bytes();
            let image = PrevalidatedBootImage::from_bytes(&bytes).expect("decode boot image");

            // Restore with default config: monotonic time must be >= pre-capture watermark and
            // restored timer process must still be alive (not expired prematurely).
            let mut restored = VmIsolate::from_snapshot(&image).expect("restore");
            let after_mono = decode_i128(
                restored
                    .run_scheduled_etf("snap_mono_limit_probe", "read_mono", &[])
                    .expect("read_mono"),
            );
            assert!(
                after_mono >= before_mono,
                "monotonic_time regressed across snapshot restore: before={before_mono}, after={after_mono}"
            );
            let alive = restored
                .run_scheduled_etf("snap_mono_limit_probe", "timer_alive", &[])
                .expect("timer_alive");
            assert_eq!(
                alive,
                ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("true"))),
                "restored WaitingTimer process must not expire prematurely on restore"
            );

            // Restore with tight `max_memory` ceiling via `from_snapshot_with_config_and_memory_limit`
            // (and multi-threaded scheduler pool) and verify `check_memory_limit()` reports overflow.
            let mut limited = VmIsolate::from_snapshot_with_config_and_memory_limit(
                &image,
                dreamvm_host_runtime::core_vm::VmIsolateConfig {
                    schedulers: 2,
                    multi_threaded: true,
                    ..dreamvm_host_runtime::core_vm::VmIsolateConfig::default()
                },
                Some(64 * 1024),
            )
            .expect("restore with max_memory");
            assert!(limited.config().multi_threaded);
            assert!(limited.sim_cluster_ref().is_none());
            let _ = limited.run_scheduled_etf(
                "snap_mono_limit_probe",
                "alloc_big_binary",
                &[Term::Integer(512 * 1024)],
            );
            assert!(
                limited.check_memory_limit().is_err(),
                "snapshot-restored VM with max_memory=64 KiB must enforce ceiling via check_memory_limit"
            );
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread");
}

#[test]
fn boot_snapshot_preserves_local_fun_arity_for_ets_select_is_function_2() {
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
            let erl_src = r#"
-module(snap_fun_arity_probe).
-export([setup/0, check_select/0]).

setup() ->
    Parent = self(),
    Owner = spawn(fun() ->
        ets:new(snap_fun_arity_tab, [set, public, named_table]),
        Bias = 10,
        F2 = fun(A, B) -> A + B + Bias end,
        F1 = fun(X) -> X + Bias end,
        ets:insert(snap_fun_arity_tab, {k2, F2}),
        ets:insert(snap_fun_arity_tab, {k1, F1}),
        Parent ! {tab_ready, self()},
        receive stop -> ok end
    end),
    receive {tab_ready, Owner} -> ok after 2000 -> error(tab_timeout) end,
    erlang:yield(),
    ok.

check_select() ->
    Ms2 = [{{'$1', '$2'}, [{is_function, '$2', 2}], ['$1']}],
    Ms1 = [{{'$1', '$2'}, [{is_function, '$2', 1}], ['$1']}],
    Ms3 = [{{'$1', '$2'}, [{is_function, '$2', 3}], ['$1']}],
    {
        ets:select(snap_fun_arity_tab, Ms2),
        ets:select(snap_fun_arity_tab, Ms1),
        ets:select(snap_fun_arity_tab, Ms3)
    }.
"#;
            let compiled = oracle
                .compile_erl(erl_src, Duration::from_secs(15))
                .expect("compile snap_fun_arity_probe");

            let mut boot_vm =
                VmIsolate::with_config(dreamvm_host_runtime::core_vm::VmIsolateConfig {
                    schedulers: 1,
                    multi_threaded: false,
                    ..dreamvm_host_runtime::core_vm::VmIsolateConfig::default()
                });
            boot_vm
                .load_bytes(&compiled.bytes, "snap_fun_arity_probe.beam")
                .expect("load snap_fun_arity_probe");
            assert_eq!(
                boot_vm
                    .run_scheduled_etf("snap_fun_arity_probe", "setup", &[])
                    .expect("setup"),
                ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("ok")))
            );

            let bytes = boot_vm
                .capture_snapshot_before_listen()
                .expect("capture snapshot")
                .to_bytes();
            let image = PrevalidatedBootImage::from_bytes(&bytes).expect("decode snapshot");
            let mut restored = VmIsolate::from_snapshot(&image).expect("restore snapshot");

            let outcome = restored
                .run_scheduled_etf("snap_fun_arity_probe", "check_select", &[])
                .expect("check_select");
            assert_eq!(
                outcome,
                ExecOutcome::Value(Term::Tuple(vec![
                    Term::List {
                        elements: vec![Term::Atom(erly_symbols::Atom::known("k2"))],
                        tail: Box::new(Term::Nil),
                    },
                    Term::List {
                        elements: vec![Term::Atom(erly_symbols::Atom::known("k1"))],
                        tail: Box::new(Term::Nil),
                    },
                    Term::Nil,
                ])),
                "restored boot snapshot must preserve FunEntry/FunLambda arity for is_function/2 match specs"
            );
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread");
}
