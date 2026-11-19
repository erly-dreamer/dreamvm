#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential & integration tests for `dreamvm-bif-pg::core_pg` against pinned OTP 29.0.5.

use std::process::{Command, Stdio};
use std::sync::Arc;

use dreamvm_bif_pg::core_pg::{
    CorePgBifRegistry, CorePgService, flush_pg_notifications_in_actor, with_core_pg_service,
};
use dreamvm_core_actor::{
    Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel, PidSlotDirectory,
    SignalEnvelope, fold_signal_into_actor, read_local_ref_id,
};
use dreamvm_core_bif::{CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{ATOM_OK, AtomTable, NodeIdentityTable, RawWord, TAG_CONS, TAG_TUPLE};
use dreamvm_test_toolchain::OtpInstallation;

struct DummyAsyncBody;
impl AsyncActorBody for DummyAsyncBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::WaitRecv
    }
}

fn run_erl_eval(otp: &OtpInstallation, expr: &str) -> String {
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args(["-noshell", "-eval", expr])
        .output()
        .expect("run erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

#[test]
fn core_pg_otp29_delta_notifications_and_exit_cleanup() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP 29.0.5");

    // 1. Verify OTP 29.0.5 `pg` monitor + join + process exit leave delta semantics
    let otp_stdout = run_erl_eval(
        &otp,
        concat!(
            "{ok, _} = pg:start_link(s_diff), ",
            "{Ref, []} = pg:monitor(s_diff, grp), ",
            "P = spawn(fun() -> receive stop -> ok end end), ",
            "ok = pg:join(s_diff, grp, P), ",
            "receive {Ref, join, grp, [P]} -> ok end, ",
            "P ! stop, ",
            "receive {Ref, leave, grp, [P]} -> ok end, ",
            "Ms = pg:get_members(s_diff, grp), ",
            "io:format(\"~p~n\", [Ms]), halt()."
        ),
    );
    assert_eq!(otp_stdout.trim(), "[]");

    // 2. Verify matching behavior on DREAM `core_pg` across real PidSlotDirectory + Actor mailbox
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let nodes = Arc::new(NodeIdentityTable::new());
    let ets = EtsRegistry::new();
    let svc = Arc::new(CorePgService::new(
        "pg_diff@localhost",
        1,
        Arc::clone(&dir),
        Arc::clone(&atoms),
        Arc::clone(&nodes),
    ));

    let (_, pid_sub, _) = dir.reserve_pid_on(0);
    let (_, pid_worker, _) = dir.reserve_pid_on(0);
    let mut actor_sub = Actor::new_rust_async(pid_sub, Box::new(DummyAsyncBody), 512, 64);
    let mut wheel = LocalTimerWheel::new(0);
    let mut owner = RegionOwner::with_capacity(512, 64);

    with_core_pg_service(Arc::clone(&svc), || {
        let scope_w = RawWord::atom(atoms.intern("s_diff"));
        let grp_w = RawWord::atom(atoms.intern("grp"));

        let mon_slot = CorePgBifRegistry::resolve_by_names("pg", "monitor", 2).unwrap();
        let (mon_ret, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [ctx.brand_raw(scope_w), ctx.brand_raw(grp_w)];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_sub,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(mon_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        let mon_ref = owner.young[mon_ret.ptr_index() + 1];
        assert_eq!(owner.young[mon_ret.ptr_index() + 2], RawWord::NIL);

        let join_slot = CorePgBifRegistry::resolve_by_names("pg", "join", 3).unwrap();
        let (j_ret, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [
                    ctx.brand_raw(scope_w),
                    ctx.brand_raw(grp_w),
                    ctx.brand_raw(pid_worker),
                ];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_worker,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(j_ret, RawWord::atom(ATOM_OK));

        // Simulate worker exit -> automatic group membership cleanup & `{Ref, leave, grp, [pid_worker]}`
        dir.release_pid(pid_worker);
        svc.on_process_exit(pid_worker);

        let get_slot = CorePgBifRegistry::resolve_by_names("pg", "get_members", 2).unwrap();
        let (ms_ret, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [ctx.brand_raw(scope_w), ctx.brand_raw(grp_w)];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_sub,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(get_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(ms_ret, RawWord::NIL);

        let slot_arc = dir.slot_for_pid(pid_sub).unwrap();
        let mut signals = Vec::new_in(OriginAlloc::new());
        slot_arc.drain_into(&mut signals);
        let mut events = Vec::new();
        for sig in signals {
            if let SignalEnvelope::Message { .. } = &sig {
                let _ = fold_signal_into_actor(&mut actor_sub, sig, &dir, &mut wheel);
                if let Some(msg) = actor_sub
                    .exec
                    .mailbox
                    .pop_front(&mut actor_sub.hot.msg_head, &mut actor_sub.hot.save_cursor)
                {
                    let tup = actor_sub.exec.heap.young.get(msg.ptr_index()..).unwrap();
                    let _ = (TAG_TUPLE, mon_ref);
                    events.push(tup[2]);
                }
            }
        }
        assert_eq!(
            events,
            vec![
                RawWord::atom(atoms.intern("join")),
                RawWord::atom(atoms.intern("leave")),
            ]
        );
    });
}

#[test]
fn core_pg_otp29_duplicate_join_demonitor_flush_and_dead_pid_parity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP 29.0.5");

    // 1. Live OTP 29.0.5 oracle for duplicate joins, leave/not_joined, repeated demonitor=ok + flush,
    //    and dead-PID join immediate MonitorDown purge.
    let otp_stdout = run_erl_eval(
        &otp,
        concat!(
            "{ok, _} = pg:start_link(s_cal), ",
            "P = spawn(fun() -> receive stop -> ok end end), ",
            "ok = pg:join(s_cal, dup_g, P), ",
            "ok = pg:join(s_cal, dup_g, P), ",
            "Len2 = length(pg:get_members(s_cal, dup_g)), ",
            "L1 = pg:leave(s_cal, dup_g, P), ",
            "Len1 = length(pg:get_members(s_cal, dup_g)), ",
            "L2 = pg:leave(s_cal, dup_g, P), ",
            "Len0 = length(pg:get_members(s_cal, dup_g)), ",
            "L3 = pg:leave(s_cal, dup_g, P), ",
            "{Ref, []} = pg:monitor(s_cal, mon_g), ",
            "ok = pg:join(s_cal, mon_g, P), ",
            "timer:sleep(15), ",
            "D1 = pg:demonitor(s_cal, Ref), ",
            "D2 = pg:demonitor(s_cal, Ref), ",
            "Flushed = receive {Ref, _, _, _} -> leaked after 0 -> clean end, ",
            "{RefDead, []} = pg:monitor(s_cal, dead_g), ",
            "Dead = spawn(fun() -> ok end), ",
            "timer:sleep(15), ",
            "ok = pg:join(s_cal, dead_g, Dead), ",
            "timer:sleep(15), ",
            "DeadLen = length(pg:get_members(s_cal, dead_g)), ",
            "DeadEvs = (fun Loop(A) -> receive {RefDead, E, dead_g, _} -> Loop([E|A]) after 10 -> lists:reverse(A) end end)([]), ",
            "P ! stop, ",
            "io:format(\"~p|~p|~p|~p|~p|~p|~p|~p|~p|~p|~p~n\", ",
            "[Len2, L1, Len1, L2, Len0, L3, D1, D2, Flushed, DeadLen, DeadEvs]), halt()."
        ),
    );
    assert_eq!(
        otp_stdout.trim(),
        "2|ok|1|ok|0|not_joined|ok|ok|clean|0|[join,leave]"
    );

    // 2. Mirror every step on DREAM `core_pg`
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let nodes = Arc::new(NodeIdentityTable::new());
    let ets = EtsRegistry::new();
    let svc = Arc::new(CorePgService::new(
        "pg_cal@localhost",
        1,
        Arc::clone(&dir),
        Arc::clone(&atoms),
        Arc::clone(&nodes),
    ));

    let (_, pid_sub, _) = dir.reserve_pid_on(0);
    let (_, pid_worker, _) = dir.reserve_pid_on(0);
    let (_, pid_dead, _) = dir.reserve_pid_on(0);
    dir.release_pid(pid_dead);

    let mut actor_sub = Actor::new_rust_async(pid_sub, Box::new(DummyAsyncBody), 512, 64);
    let mut wheel = LocalTimerWheel::new(0);
    let mut owner = RegionOwner::with_capacity(512, 64);

    let count_list = |owner: &RegionOwner, mut w: RawWord| -> usize {
        let mut n = 0;
        while w.tag() == TAG_CONS {
            n += 1;
            w = owner.young[w.ptr_index() + 1];
        }
        assert_eq!(w, RawWord::NIL);
        n
    };

    with_core_pg_service(Arc::clone(&svc), || {
        let scope_w = RawWord::atom(atoms.intern("s_cal"));
        let dup_g = RawWord::atom(atoms.intern("dup_g"));
        let mon_g = RawWord::atom(atoms.intern("mon_g"));
        let dead_g = RawWord::atom(atoms.intern("dead_g"));
        let not_joined_w = RawWord::atom(atoms.intern("not_joined"));

        let join_slot = CorePgBifRegistry::resolve_by_names("pg", "join", 3).unwrap();
        let leave_slot = CorePgBifRegistry::resolve_by_names("pg", "leave", 3).unwrap();
        let get_slot = CorePgBifRegistry::resolve_by_names("pg", "get_members", 2).unwrap();
        let mon_slot = CorePgBifRegistry::resolve_by_names("pg", "monitor", 2).unwrap();
        let demon_slot = CorePgBifRegistry::resolve_by_names("pg", "demonitor", 2).unwrap();

        // Duplicate join x2 -> len 2 -> leave -> len 1 -> leave -> len 0 -> leave -> not_joined
        for _ in 0..2 {
            let (r, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [
                        ctx.brand_raw(scope_w),
                        ctx.brand_raw(dup_g),
                        ctx.brand_raw(pid_worker),
                    ];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_worker,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(r, RawWord::atom(ATOM_OK));
        }

        let (m2, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [ctx.brand_raw(scope_w), ctx.brand_raw(dup_g)];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_sub,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(get_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(count_list(&owner, m2), 2);

        for expected_len in [1usize, 0usize] {
            let (lr, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [
                        ctx.brand_raw(scope_w),
                        ctx.brand_raw(dup_g),
                        ctx.brand_raw(pid_worker),
                    ];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_worker,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(leave_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(lr, RawWord::atom(ATOM_OK));

            let (ml, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [ctx.brand_raw(scope_w), ctx.brand_raw(dup_g)];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_sub,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(get_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(count_list(&owner, ml), expected_len);
        }

        let (l3, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [
                    ctx.brand_raw(scope_w),
                    ctx.brand_raw(dup_g),
                    ctx.brand_raw(pid_worker),
                ];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_worker,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(leave_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(l3, not_joined_w);

        // Monitor + join -> pending signal in PidSlot -> demonitor x2 returns `ok` both times AND flushes signal!
        let (mon_ret, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [ctx.brand_raw(scope_w), ctx.brand_raw(mon_g)];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_sub,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(mon_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        let mon_ref = owner.young[mon_ret.ptr_index() + 1];
        let mon_ref_id = read_local_ref_id(&owner, mon_ref).expect("valid HDR_LOCAL_REF");

        let _ = owner
            .with_bif_ctx(|ctx| {
                let args = [
                    ctx.brand_raw(scope_w),
                    ctx.brand_raw(mon_g),
                    ctx.brand_raw(pid_worker),
                ];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_worker,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();

        for _ in 0..2 {
            let (dr, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [ctx.brand_raw(scope_w), ctx.brand_raw(mon_ref)];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_sub,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(demon_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(dr, RawWord::atom(ATOM_OK));
        }

        let slot_arc = dir.slot_for_pid(pid_sub).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot_arc.drain_into(&mut drained);
        assert!(
            drained
                .iter()
                .all(|s| !matches!(s, SignalEnvelope::Message { .. })),
            "demonitor must flush pending join/leave notifications from PidSlot"
        );
        assert_eq!(
            flush_pg_notifications_in_actor(&mut actor_sub, &atoms, mon_ref_id),
            0
        );

        // Dead local PID join -> ok, get_members == [], subscriber sees [join, leave] & survives minor GC!
        let (mon_dead_ret, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [ctx.brand_raw(scope_w), ctx.brand_raw(dead_g)];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_sub,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(mon_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        let dead_ref = owner.young[mon_dead_ret.ptr_index() + 1];
        let dead_ref_id = read_local_ref_id(&owner, dead_ref).expect("valid dead_ref");

        let (dj, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [
                    ctx.brand_raw(scope_w),
                    ctx.brand_raw(dead_g),
                    ctx.brand_raw(pid_dead),
                ];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_worker,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(dj, RawWord::atom(ATOM_OK));

        let (dead_ms, _) = owner
            .with_bif_ctx(|ctx| {
                let args = [ctx.brand_raw(scope_w), ctx.brand_raw(dead_g)];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_sub,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(get_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(dead_ms, RawWord::NIL);

        slot_arc.drain_into(&mut drained);
        for sig in drained {
            let _ = fold_signal_into_actor(&mut actor_sub, sig, &dir, &mut wheel);
        }
        // Minor GC over folded mailbox entries (`Guardrail #10 & #13`)
        actor_sub.exec.heap.collect_minor(
            &mut actor_sub.exec.mailbox.entries[actor_sub.hot.msg_head as usize..],
            None,
        );
        let mut dead_evs = Vec::new();
        while let Some(msg) = actor_sub
            .exec
            .mailbox
            .pop_front(&mut actor_sub.hot.msg_head, &mut actor_sub.hot.save_cursor)
        {
            let kind = actor_sub
                .exec
                .heap
                .with_turn_read(msg, |read, _| {
                    let s = read.space_slice(msg.0);
                    let idx = msg.ptr_index();
                    let ref_w = s[idx + 1];
                    let rs = read.space_slice(ref_w.0);
                    assert_eq!(rs[ref_w.ptr_index() + 1].0, dead_ref_id);
                    s[idx + 2]
                })
                .unwrap();
            dead_evs.push(kind);
        }
        assert_eq!(
            dead_evs,
            vec![
                RawWord::atom(atoms.intern("join")),
                RawWord::atom(atoms.intern("leave")),
            ]
        );
    });
}

#[test]
fn core_pg_guardrail2_overflow_group_and_guardrail7_deep_nested_term() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let nodes = Arc::new(NodeIdentityTable::new());
    let ets = EtsRegistry::new();
    let svc = Arc::new(CorePgService::new(
        "pg_guard@localhost",
        1,
        Arc::clone(&dir),
        Arc::clone(&atoms),
        Arc::clone(&nodes),
    ));
    let (_, pid_worker, _) = dir.reserve_pid_on(0);

    with_core_pg_service(Arc::clone(&svc), || {
        let scope_w = RawWord::atom(atoms.intern("s_guard"));
        let join_slot = CorePgBifRegistry::resolve_by_names("pg", "join", 3).unwrap();
        let get_slot = CorePgBifRegistry::resolve_by_names("pg", "get_members", 2).unwrap();
        let groups_slot = CorePgBifRegistry::resolve_by_names("pg", "which_groups", 1).unwrap();

        // Guardrail #2: Tiny 8-word young space forces map + binary group key into `OverflowScratch` (`TAG_OVERFLOW`).
        let mut tiny_owner = RegionOwner::with_capacity(8, 8);
        let (j_ovf, _) = tiny_owner
            .with_bif_ctx(|ctx| {
                ctx.heap.young_top = ctx.heap.young.len();
                let k = RawWord::atom(atoms.intern("bin_key"));
                let v = alloc_binary_raw(&mut ctx.heap, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
                let map_grp = alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k, v)]).unwrap();
                assert!(ctx.has_overflow(), "must spill into OverflowScratch");
                let args = [
                    ctx.brand_raw(scope_w),
                    ctx.brand_raw(map_grp),
                    ctx.brand_raw(pid_worker),
                ];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_worker,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                    .into_result()
                    .unwrap()
                    .raw()
            })
            .unwrap();
        assert_eq!(j_ovf, RawWord::atom(ATOM_OK));

        // Guardrail #7: 5,000-deep nested 1-tuple `{{{{...}}}}` roundtrips through `raw_word_to_etf`
        // AND `etf_to_raw_word` (`which_groups`) with zero Rust call-stack recursion!
        let mut deep_owner = RegionOwner::with_capacity(16_384, 64);
        let (members_len, _) = deep_owner
            .with_bif_ctx(|ctx| {
                let mut cur = RawWord::atom(atoms.intern("leaf"));
                for _ in 0..5_000 {
                    cur = ctx.heap.alloc_tuple(&[cur]);
                }
                let args = [
                    ctx.brand_raw(scope_w),
                    ctx.brand_raw(cur),
                    ctx.brand_raw(pid_worker),
                ];
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: pid_worker,
                    atoms: &atoms,
                    ets: &ets,
                    bad_culprit: RawWord::NIL,
                };
                assert_eq!(
                    CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw(),
                    RawWord::atom(ATOM_OK)
                );

                let get_args = [cenv.ctx.brand_raw(scope_w), cenv.ctx.brand_raw(cur)];
                let ms = CorePgBifRegistry::call(get_slot, &mut cenv, &get_args)
                    .into_result()
                    .unwrap()
                    .raw();
                assert_eq!(ms.tag(), TAG_CONS);

                let wg_args = [cenv.ctx.brand_raw(scope_w)];
                let wg = CorePgBifRegistry::call(groups_slot, &mut cenv, &wg_args)
                    .into_result()
                    .unwrap()
                    .raw();
                assert!(
                    wg.tag() == TAG_CONS
                        || (wg.tag() == 0b111 && ((wg.0 >> 3) & 0b111) == TAG_CONS),
                    "expected cons or overflow-cons, got {wg:?}"
                );
                1usize
            })
            .unwrap();
        assert_eq!(members_len, 1);
    });
}
