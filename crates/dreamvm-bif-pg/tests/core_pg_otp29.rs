#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential & integration tests for `dreamvm-bif-pg::core_pg` against pinned OTP 29.0.5.

use std::process::{Command, Stdio};
use std::sync::Arc;

use dreamvm_bif_pg::core_pg::{CorePgBifRegistry, CorePgService, with_core_pg_service};
use dreamvm_core_actor::{
    Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel, PidSlotDirectory,
    SignalEnvelope, fold_signal_into_actor,
};
use dreamvm_core_bif::{CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{ATOM_OK, AtomTable, NodeIdentityTable, RawWord, TAG_TUPLE};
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
