#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::{AllocCategory, Ets};
use dreamvm_core_word::{AtomTable, RawWord};

fn unwrap_ok(res: Option<BeamExecResult>) -> (dreamvm_core_actor::Actor, RawWord) {
    match res.expect("execution must finish") {
        BeamExecResult::Ok { actor, value } => (actor, value),
        other => panic!("expected Ok, got {other:?}"),
    }
}

#[test]
fn core_bif_registry_all_modules_and_ets_match_otp29() {
    let _ = dreamvm_ets::core_bif_link_anchor();
    let baseline_ets_bytes = Ets::live_bytes();

    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c9_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let suite_src = r#"-module(c9_bif_suite).
-export([
    id/1,
    erlang_core_suite/1,
    phash2_suite/1,
    lists_suite/1,
    maps_suite/1,
    binary_suite/1,
    ets_suite/1
]).

id(X) -> X.

erlang_core_suite(Seed) ->
    L = ?MODULE:id([Seed + 10, Seed + 20, Seed + 30, Seed + 40]),
    H = erlang:hd(L),
    T = erlang:tl(L),
    Len = erlang:length(T),
    Tup0 = ?MODULE:id({alpha, Seed + 5, gamma, Seed + 9}),
    Tsz = erlang:tuple_size(Tup0),
    Tup1 = erlang:setelement(2, Tup0, Seed + 500),
    E2 = erlang:element(2, Tup1),
    E4 = erlang:element(4, Tup1),
    Self1 = erlang:self(),
    Self2 = self(),
    SameSelf = case Self1 =:= Self2 andalso is_pid(Self1) of
        true -> 1;
        false -> 0
    end,
    R1 = erlang:make_ref(),
    R2 = erlang:make_ref(),
    DistinctRef = case is_reference(R1) andalso is_reference(R2) andalso (R1 =/= R2) of
        true -> 10;
        false -> 0
    end,
    Io = ?MODULE:id([<<"ab">>, [Seed + 65, [], [<<"cd">>, Seed + 66]] | <<"efg">>]),
    Bin = erlang:iolist_to_binary(Io),
    BinPassthrough = erlang:iolist_to_binary(Bin),
    ByteSz = erlang:byte_size(BinPassthrough),
    BitSz = erlang:bit_size(BinPassthrough),
    Map0 = ?MODULE:id(#{k1 => Seed, k2 => Seed + 1, k3 => Seed + 2}),
    MapSz = erlang:map_size(Map0),
    BadMapOk = try erlang:map_size(?MODULE:id(not_a_map)) of
        _ -> 0
    catch
        error:{badmap, not_a_map} -> 77
    end,
    BinHash = erlang:phash2({Bin, binary:part(Bin, 2, 4)}, 1 bsl 20),
    H + Len + Tsz + E2 + E4 + SameSelf + DistinctRef + ByteSz + BitSz + MapSz + BadMapOk + BinHash.

phash2_suite(Seed) ->
    Big60Plus = (1 bsl 60) + Seed + 12345,
    Neg60Plus = -((1 bsl 60) + Seed + 54321),
    H1 = erlang:phash2(?MODULE:id(Seed * -987654321)),
    H2 = erlang:phash2(?MODULE:id(Big60Plus)),
    H3 = erlang:phash2(?MODULE:id(Neg60Plus), 1000000),
    H4 = erlang:phash2(?MODULE:id({atom_key, [1, 2, Seed], <<"hello world">>})),
    H5 = erlang:phash2(?MODULE:id(3.25)),
    H6 = erlang:phash2(?MODULE:id(0.0), 65536),
    H7 = erlang:phash2(?MODULE:id(-0.0), 65536),
    FlatM = ?MODULE:id(#{a => Seed, b => [Seed, Seed + 1], 42 => <<"ok">>}),
    H8 = erlang:phash2(FlatM),
    HamtM = build_map(36, Seed, #{}),
    H9 = erlang:phash2(HamtM, 1 bsl 24),
    H1 + H2 + H3 + H4 + H5 + H6 + H7 + H8 + H9.

build_map(0, _Seed, Acc) -> Acc;
build_map(N, Seed, Acc) -> build_map(N - 1, Seed, maps:put({k, N}, N + Seed, Acc)).

lists_suite(Seed) ->
    L0 = ?MODULE:id([Seed + 1, Seed + 2, Seed + 3, Seed + 4]),
    R1 = lists:reverse(L0, []),
    R2 = lists:reverse(R1, [Seed + 99, Seed + 100]),
    MExactFalse = case lists:member(?MODULE:id(1), ?MODULE:id([1.0, 2, 3])) of
        false -> 11;
        true -> 0
    end,
    MExactTrue = case lists:member(?MODULE:id(Seed + 3), R2) of
        true -> 22;
        false -> 0
    end,
    Tuples = ?MODULE:id([not_a_tuple, {short}, {1.0, Seed + 700}, {2, Seed + 800}]),
    FoundFloatKey = case lists:keyfind(?MODULE:id(1), 1, Tuples) of
        {_, Val} -> Val;
        false -> 0
    end,
    MissingKey = case lists:keyfind(?MODULE:id(999), 1, Tuples) of
        false -> 33;
        _ -> 0
    end,
    erlang:hd(R1) + erlang:length(R2) + MExactFalse + MExactTrue + FoundFloatKey + MissingKey.

maps_suite(Seed) ->
    M0 = ?MODULE:id(#{a => Seed + 10, b => Seed + 20}),
    M1 = maps:put(c, Seed + 30, M0),
    M2 = maps:put(a, Seed + 100, M1),
    G1 = maps:get(a, M2),
    ModMaps = ?MODULE:id(maps),
    GDefHit = ModMaps:get(b, M2, 9999),
    GDefMiss = ModMaps:get(missing, M2, Seed + 55),
    FindHit = case maps:find(c, M2) of
        {ok, Vc} -> Vc;
        error -> 0
    end,
    FindMiss = case maps:find(nope, M2) of
        error -> 44;
        _ -> 0
    end,
    M3 = maps:remove(b, M2),
    M3Noop = maps:remove(absent, M3),
    M4 = maps:merge(M3Noop, ?MODULE:id(#{c => Seed + 300, d => Seed + 400})),
    BadKeyCaught = try maps:get(nope, M4) of
        _ -> 0
    catch
        error:{badkey, nope} -> 66
    end,
    BadMapCaught = try maps:put(x, 1, ?MODULE:id(12345)) of
        _ -> 0
    catch
        error:{badmap, 12345} -> 88
    end,
    Hamt0 = build_imm_map(35, Seed, #{}),
    HamtGet = maps:get(35, Hamt0),
    HamtRem = maps:remove(18, Hamt0),
    HamtSz = erlang:map_size(HamtRem),
    G1 + GDefHit + GDefMiss + FindHit + FindMiss + maps:get(c, M4) + maps:get(d, M4)
        + erlang:map_size(M4) + BadKeyCaught + BadMapCaught + HamtGet + HamtSz.

build_imm_map(0, _Seed, Acc) -> Acc;
build_imm_map(N, Seed, Acc) -> build_imm_map(N - 1, Seed, maps:put(N, N * 10 + Seed, Acc)).

binary_suite(Seed) ->
    Base = erlang:iolist_to_binary([<<"0123456789abcdef">>, Seed + 64]),
    P1 = binary:part(Base, ?MODULE:id({4, 6})),
    P2 = binary:part(Base, 10, -4),
    C1 = binary:copy(P1),
    C5 = binary:copy(P2, 20),
    C0 = binary:copy(Base, 0),
    BadPart = try binary:part(Base, 10, 99) of
        _ -> 0
    catch
        error:badarg -> 51
    end,
    erlang:phash2({P1, P2, C1, C5, erlang:byte_size(C5), erlang:byte_size(C0), BadPart}, 1 bsl 26).

ets_suite(Seed) ->
    Named = ets:new(c9_named_cache, ?MODULE:id([named_table, set, public, {keypos, 2}])),
    true = (Named =:= c9_named_cache),
    true = ets:insert(c9_named_cache, {row_a, k1, Seed + 111}),
    true = ets:insert(c9_named_cache, [{row_b, k2, Seed + 222}, {row_a2, k1, Seed + 333}]),
    [{row_a2, k1, V1}] = ets:lookup(c9_named_cache, k1),
    [] = ets:lookup(c9_named_cache, missing_key),
    Elem3 = ets:lookup_element(c9_named_cache, k2, 3),
    Anon = ets:new(c9_anon_tab, ?MODULE:id([set])),
    true = is_reference(Anon),
    true = ets:insert(Anon, {42, Seed + 444, [1, 2, 3]}),
    [{42, V2, [1, 2, 3]}] = ets:lookup(Anon, 42),
    MissingElemCaught = try ets:lookup_element(Anon, 999, 2) of
        _ -> 0
    catch
        error:badarg -> 73
    end,
    V1 + Elem3 + V2 + MissingElemCaught.
"#;

    let erl_path = scratch_dir.join("c9_bif_suite.erl");
    std::fs::write(&erl_path, suite_src).unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "erlc must compile c9_bif_suite.erl cleanly"
    );

    let eval_expr = "\
        R1 = c9_bif_suite:erlang_core_suite(7), \
        R2 = c9_bif_suite:phash2_suite(7), \
        R3 = c9_bif_suite:lists_suite(7), \
        R4 = c9_bif_suite:maps_suite(7), \
        R5 = c9_bif_suite:binary_suite(7), \
        R6 = c9_bif_suite:ets_suite(7), \
        io:format(\"~w ~w ~w ~w ~w ~w~n\", [R1, R2, R3, R4, R5, R6]), \
        halt(0).";
    let otp_out = Command::new(erl)
        .args([
            "-noshell",
            "-pa",
            scratch_dir.to_str().unwrap(),
            "-eval",
            eval_expr,
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        otp_out.status.success(),
        "OTP 29 oracle failed: {otp_out:?}"
    );
    let oracle: Vec<i64> = String::from_utf8(otp_out.stdout)
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse::<i64>().unwrap())
        .collect();
    assert_eq!(oracle.len(), 6);

    {
        let atoms = AtomTable::with_bootstrap();
        let mut server = CodeServer::new();
        let beam_bytes = std::fs::read(scratch_dir.join("c9_bif_suite.beam")).unwrap();
        server.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());

        let exports = [
            "erlang_core_suite",
            "phash2_suite",
            "lists_suite",
            "maps_suite",
            "binary_suite",
            "ets_suite",
        ];

        for (idx, &fun_name) in exports.iter().enumerate() {
            // Run with tight `young_cap = 32` to stress Minor GC + `OverflowScratch` promotion!
            // Like an OTP process it starts without an old heap: its first minor
            // collection with mature data sizes one (`minor_collection`).
            let (actor, val) = unwrap_ok(execute_beam_mfa(
                &server,
                &atoms,
                "c9_bif_suite",
                fun_name,
                &[RawWord::small(7)],
                32,
                0,
            ));
            assert_eq!(
                val.as_small(),
                Some(oracle[idx]),
                "c9_bif_suite:{fun_name}(7) diverged from OTP 29!"
            );
            if fun_name == "maps_suite" {
                assert!(
                    actor.exec.heap.minor_gc_count >= 2,
                    "{fun_name} with young_cap=32 must exercise Minor GC"
                );
            }
            // `phash2_suite`'s integers past 2^59 are bignums, as in OTP. Their
            // survivors outgrow the old heap and its last collection is a full
            // sweep, which resets `minor_gc_count` (`GEN_GCS`), so count every
            // collection instead.
            if fun_name == "phash2_suite" {
                assert!(
                    actor.exec.heap.gc_count >= 2,
                    "{fun_name} with young_cap=32 must exercise GC"
                );
            }
        }

        // Verify `16 B` `BifIC` slots were populated by `CoreBifRegistry` hits!
        let active_mod = server.get_active(atoms.intern("c9_bif_suite")).unwrap();
        let resolved_bif_ics = active_mod
            .bif_ics
            .iter()
            .filter(|ic| matches!(ic.probe_slot(), Some(Some(_))))
            .count();
        assert!(
            resolved_bif_ics >= 15,
            "expected >= 15 populated CoreBifRegistry BifIC slots, got {resolved_bif_ics}"
        );

        // Verify `OriginAlloc<Ets>` actively tracks allocated ETS shards while `server` is alive!
        assert!(
            Ets::live_bytes() > baseline_ets_bytes,
            "OriginAlloc<Ets> must account for live ETS tables"
        );
    }

    // Dropping `CodeServer` must release 100% of `OriginAlloc<Ets>` bytes!
    assert_eq!(
        Ets::live_bytes(),
        baseline_ets_bytes,
        "OriginAlloc<Ets> leaked bytes after CodeServer drop"
    );

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
