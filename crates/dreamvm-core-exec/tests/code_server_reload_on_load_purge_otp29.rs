#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::{Arc, Mutex};

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeGen, CodeLoadError, CodeServer};
use dreamvm_core_exec::{CodeOnLoadFailure, SimCluster};
use dreamvm_core_heap::{AllocCategory, Code, Processes};
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};

static SERIAL_CODE_TEST: Mutex<()> = Mutex::new(());

fn det_imm(d: &DetachedTerm) -> RawWord {
    match d {
        DetachedTerm::Immediate(w) => *w,
        other => panic!("expected DetachedTerm::Immediate, got {other:?}"),
    }
}

fn compile_erl_to_bytes(scratch_dir: &std::path::Path, subdir_tag: &str, src: &str) -> Vec<u8> {
    let mod_decl = src
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("-module(")
                .and_then(|r| r.strip_suffix(")."))
        })
        .expect("missing -module(...) declaration");
    let build_dir = scratch_dir.join(subdir_tag);
    std::fs::create_dir_all(&build_dir).unwrap();
    let erl_path = build_dir.join(format!("{mod_decl}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args([
            "-o",
            build_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "erlc failed on {subdir_tag}/{mod_decl}.erl"
    );
    let beam_path = build_dir.join(format!("{mod_decl}.beam"));
    std::fs::read(&beam_path).unwrap()
}

#[test]
fn two_generation_code_server_on_load_isolation_check_process_code_and_purge_match_otp29() {
    let _ = dreamvm_ets::core_bif_link_anchor();
    let _guard = SERIAL_CODE_TEST.lock().unwrap();
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c13_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).unwrap();

    // 1. Helper & client modules (stay at generation 1 across all reloads of `c13_hot`).
    let helper_src = r#"-module(c13_helper).
-export([init_cfg_table/0, block_wait/1, call_fun_caught/2, observe_down/1]).

init_cfg_table() ->
    _ = ets:new(c13_cfg, [set, public, named_table]),
    ok.

block_wait(NotifyPid) ->
    NotifyPid ! {ready, self()},
    receive
        {finish, X} -> X + 1
    end.

call_fun_caught(F, Arg) ->
    try F(Arg) of
        V -> {ok, V}
    catch
        error:{badfun, _} -> badfun_caught
    end.

observe_down(TargetPid) ->
    Ref = erlang:monitor(process, TargetPid),
    receive
        {'DOWN', Ref, process, TargetPid, Reason} -> Reason
    end.
"#;

    let client_src = r#"-module(c13_client).
-export([call_hot/1, call_hot_caught/1]).

call_hot(X) ->
    c13_hot:compute(X).

call_hot_caught(X) ->
    try c13_hot:compute(X) of
        V -> {ok, V}
    catch
        error:undef -> undef_caught
    end.
"#;

    // `c13_hot` v0_qual_undef: initial `-on_load` makes a *qualified* `c13_hot:compute(1)` call ->
    // in OTP 29, exports are not public during `on_load`, so it must crash with `undef` and abort!
    let hot_v0_qual_src = r#"-module(c13_hot).
-on_load(boot_init/0).
-export([compute/1]).

boot_init() ->
    _ = c13_hot:compute(1),
    ok.

compute(X) -> X + 1.
"#;

    // `c13_hot` v1: `-on_load(boot_init/0)` sleeps 25ms, makes intra-module local calls + local
    // closure call while `ON_LOAD_PENDING`, populates named ETS table `c13_cfg`, and returns `ok`.
    let hot_v1_src = r#"-module(c13_hot).
-on_load(boot_init/0).
-export([
    compute/1,
    make_adder/1,
    linger_ip/1,
    linger_call/1,
    linger_try/1
]).

boot_init() ->
    receive after 25 -> ok end,
    Base = local_seed(1),
    Wrap = fun(Z) -> Z + 0 end,
    Factor = Wrap(seed_factor(Base)),
    true = ets:insert(c13_cfg, {mult, Factor}),
    ok.

local_seed(X) -> X + 2.
seed_factor(B) -> B.

compute(X) ->
    [{mult, M}] = ets:lookup(c13_cfg, mult),
    X * M + 100.

make_adder(K) ->
    fun(X) -> X + K + 1000 end.

linger_ip(NotifyPid) ->
    case is_pid(NotifyPid) of
        true -> NotifyPid ! {ip_ready, self()};
        false -> ok
    end,
    receive
        check_self_old ->
            erlang:check_process_code(self(), c13_hot);
        release ->
            done_v1
    end.

linger_call(NotifyPid) ->
    R = c13_helper:block_wait(NotifyPid),
    R + 10.

linger_try(NotifyPid) ->
    try c13_helper:block_wait(NotifyPid) of
        V -> V + 20
    catch
        throw: T -> T
    end.
"#;

    // `c13_hot` v2_bad: `-on_load` returns `{error, rejected}` -> must abort without touching `v1`!
    let hot_v2_bad_src = r#"-module(c13_hot).
-on_load(boot_init/0).
-export([compute/1]).

boot_init() ->
    {error, rejected}.

compute(X) -> X * 999.
"#;

    // `c13_hot` v2_good: `-on_load` sleeps 15ms, updates ETS `{mult, 10}`, and returns `ok`.
    let hot_v2_good_src = r#"-module(c13_hot).
-on_load(boot_init/0).
-export([compute/1]).

boot_init() ->
    receive after 15 -> ok end,
    NewMult = seed_factor(5),
    true = ets:insert(c13_cfg, {mult, NewMult}),
    ok.

seed_factor(B) -> B * 2.

compute(X) ->
    [{mult, M}] = ets:lookup(c13_cfg, mult),
    X * M + 200.
"#;

    // `c13_hot` v3: loaded after `v1` is purged!
    let hot_v3_src = r#"-module(c13_hot).
-export([compute/1]).

compute(X) ->
    X * 50 + 300.
"#;

    let helper_bytes = compile_erl_to_bytes(&scratch_dir, "helper", helper_src);
    let client_bytes = compile_erl_to_bytes(&scratch_dir, "client", client_src);
    let v0_qual_bytes = compile_erl_to_bytes(&scratch_dir, "v0_qual", hot_v0_qual_src);
    let v1_bytes = compile_erl_to_bytes(&scratch_dir, "v1", hot_v1_src);
    let v2_bad_bytes = compile_erl_to_bytes(&scratch_dir, "v2_bad", hot_v2_bad_src);
    let v2_good_bytes = compile_erl_to_bytes(&scratch_dir, "v2_good", hot_v2_good_src);
    let v3_bytes = compile_erl_to_bytes(&scratch_dir, "v3", hot_v3_src);

    // Verify OTP 29 oracle values for v0_qual (`on_load_failure`), v1, v2_good, and v3 + purged closure `{badfun, _}` + `delete_module` `undef`!
    let sub_v0 = scratch_dir.join("otp_v0");
    let sub_v1 = scratch_dir.join("otp_v1");
    let sub_v2 = scratch_dir.join("otp_v2");
    let sub_v3 = scratch_dir.join("otp_v3");
    std::fs::create_dir_all(&sub_v0).unwrap();
    std::fs::create_dir_all(&sub_v1).unwrap();
    std::fs::create_dir_all(&sub_v2).unwrap();
    std::fs::create_dir_all(&sub_v3).unwrap();
    std::fs::write(sub_v0.join("c13_hot.beam"), &v0_qual_bytes).unwrap();
    std::fs::write(sub_v1.join("c13_hot.beam"), &v1_bytes).unwrap();
    std::fs::write(sub_v2.join("c13_hot.beam"), &v2_good_bytes).unwrap();
    std::fs::write(sub_v3.join("c13_hot.beam"), &v3_bytes).unwrap();
    std::fs::write(sub_v1.join("c13_helper.beam"), &helper_bytes).unwrap();
    std::fs::write(sub_v1.join("c13_client.beam"), &client_bytes).unwrap();

    let eval_oracle = format!(
        "logger:set_primary_config(level, none), \
         {{module, c13_helper}} = code:load_abs(\"{v1}/c13_helper\"), \
         {{module, c13_client}} = code:load_abs(\"{v1}/c13_client\"), \
         ok = c13_helper:init_cfg_table(), \
         {{error, on_load_failure}} = code:load_abs(\"{v0}/c13_hot\"), \
         {{module, c13_hot}} = code:load_abs(\"{v1}/c13_hot\"), \
         R_V1 = c13_client:call_hot(7), \
         F_V1 = c13_hot:make_adder(5), \
         Linger = spawn(c13_hot, linger_call, [self()]), \
         receive {{ready, _}} -> ok end, \
         {{module, c13_hot}} = code:load_abs(\"{v2}/c13_hot\"), \
         R_V2 = c13_client:call_hot(7), \
         OldCheck = erlang:check_process_code(Linger, c13_hot), \
         Soft1 = code:soft_purge(c13_hot), \
         {{ok, F_PrePurge}} = c13_helper:call_fun_caught(F_V1, 20), \
         Ref = erlang:monitor(process, Linger), \
         Purged = code:purge(c13_hot), \
         DownReason = receive {{'DOWN', Ref, process, Linger, DR}} -> DR end, \
         F_PostPurge = c13_helper:call_fun_caught(F_V1, 20), \
         {{module, c13_hot}} = code:load_abs(\"{v3}/c13_hot\"), \
         R_V3 = c13_client:call_hot(7), \
         true = code:soft_purge(c13_hot), \
         true = erlang:delete_module(c13_hot), \
         AfterDel = c13_client:call_hot_caught(7), \
         io:format(\"ORACLE: ~w ~w ~w ~w ~w ~w ~w ~w ~w ~w~n\", \
             [R_V1, R_V2, OldCheck, Soft1, F_PrePurge, Purged, DownReason, F_PostPurge, R_V3, AfterDel]), \
         halt(0).",
        v0 = sub_v0.display(),
        v1 = sub_v1.display(),
        v2 = sub_v2.display(),
        v3 = sub_v3.display(),
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let otp_out = Command::new(erl)
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args(["-noshell", "-eval", &eval_oracle])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        otp_out.status.success(),
        "OTP 29 oracle failed: {otp_out:?}"
    );
    let stdout = String::from_utf8(otp_out.stdout).unwrap();
    let oracle_line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("ORACLE: "))
        .expect("missing ORACLE line");
    assert_eq!(
        oracle_line.trim(),
        "121 270 true false 1025 true killed badfun_caught 650 undef_caught"
    );

    // ------------------------------------------------------------------------
    // Execute Full 2-Generation Lifecycle on DREAM `SimCluster` (4 Schedulers)
    // ------------------------------------------------------------------------
    let baseline_proc_bytes = Processes::live_bytes();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&helper_bytes, &atoms).unwrap());
    cs.register_module(load_beam_module(&client_bytes, &atoms).unwrap());
    let helper_atom = atoms.intern("c13_helper");
    let client_atom = atoms.intern("c13_client");
    let hot_atom = atoms.intern("c13_hot");
    let helper_ep_before = cs.module_epoch_of(helper_atom);
    let client_ep_before = cs.module_epoch_of(client_atom);

    {
        let mut sim = SimCluster::with_code_and_atoms(
            4,
            0xC0DE_1313_2026_0001,
            Arc::new(cs),
            Arc::clone(&atoms),
        );

        let init_tbl = sim.spawn_beam_mfa("c13_helper", "init_cfg_table", &[]);
        sim.run_until_quiescent(32, 200);
        assert_eq!(
            det_imm(
                &sim.completed_record(init_tbl)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::atom(ATOM_OK)
        );

        // Phase 0: `v0_qual` (`-on_load` calling qualified `c13_hot:compute(1)`) crashes with
        // `undef` and aborts cleanly, matching OTP 29 `{error, on_load_failure}`!
        let v0_mod = load_beam_module(&v0_qual_bytes, &atoms).unwrap();
        assert!(matches!(
            sim.load_beam_module(v0_mod, 32, 500),
            Err(CodeOnLoadFailure::Crashed(_))
        ));
        assert!(sim.code_server.get_active(hot_atom).is_none());
        assert!(sim.code_server.get_pending(hot_atom).is_none());

        // Phase 1: Stage `v1` (`on_load` sleeps 25ms) AND spawn an external caller `c13_client:call_hot(7)`
        // BEFORE `v1`'s `on_load` finishes -> external caller MUST park (`ParkOnLoadPending`) and
        // succeed with `121` once `v1` commits!
        let v1_mod = load_beam_module(&v1_bytes, &atoms).unwrap();
        assert!(v1_mod.on_load_entry_pc.is_some());
        let v1_owner = sim
            .stage_beam_on_load(v1_mod)
            .unwrap()
            .expect("v1 has -on_load");
        assert!(sim.code_server.has_pending_on_load(hot_atom));
        assert_eq!(sim.code_server.module_epoch_of(hot_atom), 0);

        let early_caller = sim.spawn_beam_mfa(
            "c13_client",
            "call_hot",
            &[DetachedTerm::immediate(RawWord::small(7))],
        );

        // Step until `v1_owner` completes (virtual time advances 0 -> 25ms by jumping
        // straight to the due epoch, without real sleeping or busy-spinning!).
        let mut steps = 0usize;
        while steps < 500 && sim.completed_record(v1_owner).is_none() {
            assert!(sim.step_one_cluster_turn(32));
            steps += 1;
        }
        assert!(
            sim.completed_record(early_caller).is_none(),
            "external first-load caller must remain parked until commit_on_load!"
        );
        assert_eq!(sim.virtual_ms, 25);

        sim.finish_staged_on_load(hot_atom, v1_owner).unwrap();
        let v1_ep = sim.code_server.module_epoch_of(hot_atom);
        assert!(v1_ep >= 1);

        // Now `early_caller` wakes up automatically and completes with `121`!
        sim.run_until_quiescent(32, 500);
        let r_early = sim
            .completed_record(early_caller)
            .unwrap()
            .normal_return
            .unwrap();
        assert_eq!(det_imm(&r_early), RawWord::small(121));

        // Phase 2: Failed `-on_load` (`v2_bad` returning `{error, rejected}`) rolls back `pending`
        // without disturbing `v1` (`curr`) or `old`!
        let v2_bad_mod = load_beam_module(&v2_bad_bytes, &atoms).unwrap();
        let bad_res = sim.load_beam_module(v2_bad_mod, 32, 500);
        assert!(matches!(bad_res, Err(CodeOnLoadFailure::ReturnedNonOk(_))));
        assert!(sim.code_server.get_old(hot_atom).is_none());
        assert_eq!(sim.code_server.module_epoch_of(hot_atom), v1_ep);

        let still_v1_caller = sim.spawn_beam_mfa(
            "c13_client",
            "call_hot",
            &[DetachedTerm::immediate(RawWord::small(7))],
        );
        sim.run_until_quiescent(32, 500);
        assert_eq!(
            det_imm(
                &sim.completed_record(still_v1_caller)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::small(121)
        );

        // Phase 3: Spawn 3 lingering actors in `v1` (`IP`, `call_frames`, `catch_frames`) AND
        // capture a `v1` closure `FunV1 = c13_hot:make_adder(5)`!
        let fun_maker = sim.spawn_beam_mfa(
            "c13_hot",
            "make_adder",
            &[DetachedTerm::immediate(RawWord::small(5))],
        );
        sim.run_until_quiescent(32, 500);
        let fun_v1 = sim
            .completed_record(fun_maker)
            .unwrap()
            .normal_return
            .unwrap();

        let sink_pid = sim.spawn_beam_mfa(
            "c13_hot",
            "linger_ip",
            &[DetachedTerm::immediate(RawWord::nil())],
        );
        let linger_call_pid = sim.spawn_beam_mfa(
            "c13_hot",
            "linger_call",
            &[DetachedTerm::immediate(sink_pid)],
        );
        let linger_try_pid = sim.spawn_beam_mfa(
            "c13_hot",
            "linger_try",
            &[DetachedTerm::immediate(sink_pid)],
        );
        sim.run_until_quiescent(32, 500);

        // Phase 4: Stage `v2_good` (`on_load` sleeps 15ms) and run a concurrent caller BEFORE
        // `v2_good` commits -> concurrent caller MUST still observe `v1` (`121`)!
        let v2_good_mod = load_beam_module(&v2_good_bytes, &atoms).unwrap();
        let v2_owner = sim
            .stage_beam_on_load(v2_good_mod)
            .unwrap()
            .expect("v2_good has -on_load");

        let during_reload_caller = sim.spawn_beam_mfa(
            "c13_client",
            "call_hot",
            &[DetachedTerm::immediate(RawWord::small(7))],
        );
        while sim.completed_record(during_reload_caller).is_none() {
            assert!(sim.step_one_cluster_turn(32));
        }
        assert_eq!(
            det_imm(
                &sim.completed_record(during_reload_caller)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::small(121),
            "concurrent external caller during reload on_load must still observe prior curr (v1)!"
        );

        // Now let `v2_owner` finish its 15ms sleep and commit `v2_good` (`v1 -> old`, `v2_good -> curr`)!
        while sim.completed_record(v2_owner).is_none() {
            assert!(sim.step_one_cluster_turn(32));
        }
        sim.finish_staged_on_load(hot_atom, v2_owner).unwrap();

        // Verify per-module `ModuleEpoch`: `c13_hot` bumped, while `c13_helper` & `c13_client` stayed untouched!
        let v2_ep = sim.code_server.module_epoch_of(hot_atom);
        assert!(v2_ep > v1_ep);
        assert_eq!(
            sim.code_server.module_epoch_of(helper_atom),
            helper_ep_before
        );
        assert_eq!(
            sim.code_server.module_epoch_of(client_atom),
            client_ep_before
        );

        // Verify `ExportIC` invalidates and routes to `v2_good` (`270`)!
        let v2_caller = sim.spawn_beam_mfa(
            "c13_client",
            "call_hot",
            &[DetachedTerm::immediate(RawWord::small(7))],
        );
        sim.run_until_quiescent(32, 500);
        assert_eq!(
            det_imm(
                &sim.completed_record(v2_caller)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::small(270)
        );

        // Phase 5: Verify `check_process_code` across all 3 lingering representations (`IP`, `call_frames`, `catch_frames`)!
        assert!(sim.check_process_code(sink_pid, "c13_hot", CodeGen::Old));
        assert!(sim.check_process_code(linger_call_pid, "c13_hot", CodeGen::Old));
        assert!(sim.check_process_code(linger_try_pid, "c13_hot", CodeGen::Old));
        assert!(!sim.check_process_code(sink_pid, "c13_hot", CodeGen::Current));

        // Verify `.beam` `erlang:check_process_code(self(), c13_hot)` BIF inside `sink_pid` returns `true`
        // (and `sink_pid` then exits, leaving `linger_call_pid` and `linger_try_pid` lingering in `old`)!
        let check_self_atom = atoms.intern("check_self_old");
        sim.send_external(
            sink_pid,
            DetachedTerm::immediate(RawWord::atom(check_self_atom)),
        );
        sim.run_until_quiescent(32, 500);
        assert_eq!(
            det_imm(
                &sim.completed_record(sink_pid)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::atom(dreamvm_core_word::ATOM_TRUE)
        );

        // Calling `FunV1(20)` BEFORE purge still works (`{ok, 1025}`)!
        let pre_purge_fun_call = sim.spawn_beam_mfa(
            "c13_helper",
            "call_fun_caught",
            &[fun_v1.clone(), DetachedTerm::immediate(RawWord::small(20))],
        );
        sim.run_until_quiescent(32, 500);
        let pre_rec = sim
            .completed_record(pre_purge_fun_call)
            .unwrap()
            .normal_return
            .unwrap();
        let mut inspect_heap = dreamvm_core_heap::RegionOwner::with_capacity(32, 32);
        let pre_w = pre_rec.materialize_into(&mut inspect_heap);
        inspect_heap
            .with_turn_read(pre_w, |read, bw| {
                assert_eq!(
                    read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                    Some(ATOM_OK)
                );
                assert_eq!(
                    read.tuple_element_1based(bw, 2).unwrap().as_small(),
                    Some(1025)
                );
            })
            .unwrap();

        // `soft_purge` MUST return `false` while `linger_call_pid` & `linger_try_pid` hold `old` frames,
        // and loading `v3` or `delete_module` MUST fail with `NotPurged`!
        assert!(!sim.soft_purge("c13_hot"));
        let v3_blocked = load_beam_module(&v3_bytes, &atoms).unwrap();
        assert!(matches!(
            sim.load_beam_module(v3_blocked, 32, 100),
            Err(CodeOnLoadFailure::Load(CodeLoadError::NotPurged))
        ));
        assert_eq!(sim.delete_module("c13_hot"), Err(CodeLoadError::NotPurged));

        // Phase 6: Monitor `linger_call_pid`, run `purge("c13_hot")`, verify `OriginAlloc<Code>` drops,
        // lingering processes die with `:killed`, and `FunV1(20)` now raises `{badfun, _}`!
        let down_observer = sim.spawn_beam_mfa(
            "c13_helper",
            "observe_down",
            &[DetachedTerm::immediate(linger_call_pid)],
        );
        sim.run_until_quiescent(32, 200);

        let code_bytes_before_purge = Code::live_bytes();
        assert!(
            sim.purge("c13_hot"),
            "purge must return true when killing lingering processes"
        );
        let code_bytes_after_purge = Code::live_bytes();
        assert!(
            code_bytes_after_purge < code_bytes_before_purge,
            "OriginAlloc<Code> must reclaim v1 CodeModule immediately upon purge ({code_bytes_before_purge} -> {code_bytes_after_purge})"
        );
        assert!(sim.soft_purge("c13_hot"));

        sim.run_until_quiescent(32, 500);
        let killed_atom = atoms.intern("killed");
        assert_eq!(
            det_imm(
                &sim.completed_record(down_observer)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::atom(killed_atom)
        );
        assert_eq!(
            det_imm(&sim.completed_record(linger_try_pid).unwrap().exit_reason),
            RawWord::atom(killed_atom)
        );

        let post_purge_fun_call = sim.spawn_beam_mfa(
            "c13_helper",
            "call_fun_caught",
            &[fun_v1, DetachedTerm::immediate(RawWord::small(20))],
        );
        sim.run_until_quiescent(32, 500);
        let badfun_caught_atom = atoms.intern("badfun_caught");
        assert_eq!(
            det_imm(
                &sim.completed_record(post_purge_fun_call)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::atom(badfun_caught_atom)
        );

        // Phase 7: Load `v3` (`650`), then `delete_module("c13_hot")` (`undef_caught`) and purge!
        let v3_mod = load_beam_module(&v3_bytes, &atoms).unwrap();
        sim.load_beam_module(v3_mod, 32, 200).unwrap();
        let v3_caller = sim.spawn_beam_mfa(
            "c13_client",
            "call_hot",
            &[DetachedTerm::immediate(RawWord::small(7))],
        );
        sim.run_until_quiescent(32, 500);
        assert_eq!(
            det_imm(
                &sim.completed_record(v3_caller)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::small(650)
        );

        // Because loading `v3` moved `v2 -> old`, `delete_module` is rejected until `soft_purge` clears `v2`!
        assert_eq!(sim.delete_module("c13_hot"), Err(CodeLoadError::NotPurged));
        assert!(sim.soft_purge("c13_hot"));
        assert_eq!(sim.delete_module("c13_hot"), Ok(true));
        assert_eq!(sim.code_server.module_epoch_of(hot_atom), 0);

        let undef_caller = sim.spawn_beam_mfa(
            "c13_client",
            "call_hot_caught",
            &[DetachedTerm::immediate(RawWord::small(7))],
        );
        sim.run_until_quiescent(32, 500);
        let undef_caught_atom = atoms.intern("undef_caught");
        assert_eq!(
            det_imm(
                &sim.completed_record(undef_caller)
                    .unwrap()
                    .normal_return
                    .unwrap()
            ),
            RawWord::atom(undef_caught_atom)
        );

        assert!(sim.soft_purge("c13_hot"));
        sim.clear_completed_records();
    }

    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "OriginAlloc<Processes> must return to exact baseline after SimCluster drop"
    );
    let _ = std::fs::remove_dir_all(&scratch_dir);
}

#[test]
fn sim_autoload_name_mismatch_marks_failed_without_staging() {
    let _guard = SERIAL_CODE_TEST.lock().unwrap();
    let scratch_dir = std::env::temp_dir().join(format!(
        "dreamvm_micro_exec_autoload_mismatch_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).unwrap();

    // The autoload source answers the requested name `sim_stage_alias` with
    // the bytes of another module, `sim_stage_real`: a name mismatch at the
    // post-decode boundary.
    let real_src = r#"-module(sim_stage_real).
-export([val/0]).
val() -> 41.
"#;
    let caller_src = r#"-module(sim_stage_caller).
-export([go/0]).
go() ->
    try sim_stage_alias:val() of
        V -> {ok, V}
    catch
        error:undef -> undef_caught
    end.
"#;
    let real_bytes = compile_erl_to_bytes(&scratch_dir, "real", real_src);
    let caller_bytes = compile_erl_to_bytes(&scratch_dir, "caller", caller_src);

    let baseline_proc_bytes = Processes::live_bytes();
    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        cs.register_module(load_beam_module(&caller_bytes, &atoms).unwrap());
        cs.set_autoloader(Arc::new(move |name: &str, _: &[String]| {
            (name == "sim_stage_alias")
                .then(|| (real_bytes.clone(), "sim_stage_real.beam".to_string()))
        }));
        let mut sim = SimCluster::with_code_and_atoms(2, 21, Arc::new(cs), Arc::clone(&atoms));

        let caller = sim.spawn_beam_mfa("sim_stage_caller", "go", &[]);
        sim.run_until_quiescent(2000, 20_000);

        let undef_caught_atom = atoms.intern("undef_caught");
        assert_eq!(
            det_imm(&sim.completed_record(caller).unwrap().normal_return.unwrap()),
            RawWord::atom(undef_caught_atom),
            "the mismatched autoload must fail as undef, never run the other module"
        );

        let alias_atom = atoms.intern("sim_stage_alias");
        assert!(
            !sim.code_server.may_have_code(alias_atom),
            "the requested name must stay a failed autoload"
        );
        let real_atom = atoms.intern("sim_stage_real");
        assert!(
            sim.code_server.get_active(real_atom).is_none(),
            "the rejected module bytes must not be staged or committed"
        );
        sim.clear_completed_records();
    }
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "OriginAlloc<Processes> must return to exact baseline after SimCluster drop"
    );
    let _ = std::fs::remove_dir_all(&scratch_dir);
}
