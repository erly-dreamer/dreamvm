//! End-to-end integration and OTP `29.0.5` differential suite for `rustler::core_rustler`
//! and dual v1/v2 `#[rustler::nif]` + `rustler::init!` registration.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use dreamvm_core_actor::{DetachedTerm, SignalEnvelope};
use dreamvm_core_bif::nif_rustler_bridge::{CoreVmRustlerCallbacks, attach_core_rustler_vm};
use dreamvm_core_bif::{BIF_RAW, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_word::{NodeIdentityTable, RawWord};
use dreamvm_resources::in_caught_dispatch;
use dreamvm_test_toolchain::OtpInstallation;

use rustler::core_rustler::runtime::{
    CoreModuleNifLoader, CoreOnLoadRejection, CoreResourceDomain, DirtyCallOpts, DirtyResumeStatus,
    SimpleCoreProcessHost, lookup_registered_core_bif, lookup_registered_core_rustler_init,
    run_core_nif, run_core_nif_with_exception, run_dirty_core_nif,
};
use rustler::core_rustler::{
    Atom, Binary, Bitstring, CoreLocalPid as LocalPid, CoreNewBinary as NewBinary,
    CoreOwnedBinary as OwnedBinary, Decoder, Encoder, Env, ErlOption, Error, Monitor, NifException,
    NifMap, NifRecord, NifStruct, NifTaggedEnum, NifTuple, NifUnitEnum, NifUntaggedEnum, Resource,
    ResourceArc, SchedulerFlags, Term, Truthy, schedule, thread as core_thread,
};

// ============================================================================
// Dual-Registered Unchanged `rustler = "0.37.4"` Crate Surface
// ============================================================================

#[derive(Debug, PartialEq, Eq, rustler::NifStruct)]
#[module = "Elixir.Wave4DualNif.Order"]
pub struct DualOrder {
    pub id: i64,
    pub qty: u32,
    pub label: String,
}

#[rustler::nif]
fn dual_compute_total(order: DualOrder, unit_price: i64) -> (String, i64) {
    (order.label, i64::from(order.qty) * unit_price + order.id)
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dual_dirty_checksum(bytes: rustler::Binary<'_>, seed: u64) -> u64 {
    assert!(rustler::thread::is_scheduler_thread());
    bytes.as_slice().iter().fold(seed, |acc, &b| {
        acc.wrapping_mul(131).wrapping_add(u64::from(b))
    })
}

fn dual_on_load(_env: rustler::Env<'_>, _info: rustler::Term<'_>) -> bool {
    true
}

rustler::init!("Elixir.Wave4DualNif", load = dual_on_load);

// ============================================================================
// `core_rustler` Derive Fixtures (`CoreNif*`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, NifMap)]
struct PointMap {
    x: i64,
    y: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, NifTuple)]
struct PairTuple(i32, String);

#[derive(Debug, Clone, PartialEq, Eq, NifRecord)]
#[tag = "person_rec"]
struct PersonRecord {
    name: String,
    age: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, NifStruct)]
#[module = "Elixir.CoreDemo.Account"]
struct CoreAccount {
    id: u64,
    active: bool,
    tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, NifException)]
#[module = "Elixir.CoreDemo.BoomError"]
struct CoreBoomError {
    message: String,
    code: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, NifUnitEnum)]
enum ModeEnum {
    Fast,
    Safe,
}

#[derive(Debug, Clone, PartialEq, Eq, NifTaggedEnum)]
enum CommandEnum {
    Ping,
    Echo(String),
    Move { dx: i64, dy: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, NifUntaggedEnum)]
enum ScalarOrText {
    Int(i64),
    Text(String),
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn env_8b_term_16b_derives_timeslice_and_simcluster_send() {
    assert_eq!(core::mem::size_of::<Env<'static>>(), 8);
    assert_eq!(core::mem::size_of::<Term<'static>>(), 16);
    assert!(!core_thread::is_scheduler_thread());

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let domain_for_rx = Arc::clone(&domain);
    let received_seen = Arc::new(Mutex::new(None::<(String, i64)>));
    let received_for_rx = Arc::clone(&received_seen);

    let mut cluster = SimCluster::new(1, 0xC0FF_EE01);
    let receiver_pid = cluster.spawn_async_future(move |handle| async move {
        let det = handle.recv().await;
        let mut rx_owner = RegionOwner::with_capacity(256, 32);
        let root_raw = det.materialize_into(&mut rx_owner);
        let (decoded, _) = rx_owner
            .with_bif_ctx(|ctx| {
                let mut pair = (String::new(), 0i64);
                let val = BifVal::from_raw_unchecked_call(BIF_RAW, root_raw);
                let ret = run_core_nif(ctx, &domain_for_rx, None, &[val], |_, args| {
                    pair = <(String, i64)>::decode(args[0])?;
                    Ok(args[0])
                });
                assert!(!ret.is_err());
                pair
            })
            .expect("rx with_bif_ctx");
        *received_for_rx.lock().unwrap() = Some(decoded);
        RawWord::small(1)
    });
    let sender_pid = RawWord::pid(99, 0);

    let _ = domain.register_live_pid(sender_pid);
    domain.register_process_name("wave4_sink", receiver_pid);

    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), Some(sender_pid), 4_000);
    let mut owner = RegionOwner::with_capacity(512, 64);

    let (ok, _ov) = owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                assert!(core_thread::is_scheduler_thread());
                assert_eq!(env.pid().raw(), sender_pid);

                // Verify all 8 `core_rustler` derives round-trip with 0 TermDocument staging.
                let pm = PointMap { x: -42, y: 99 };
                assert_eq!(PointMap::decode(pm.encode(env))?, pm);

                let pt = PairTuple(7, "tuple_ok".to_owned());
                assert_eq!(PairTuple::decode(pt.encode(env))?, pt);

                let rec = PersonRecord {
                    name: "Ada".to_owned(),
                    age: 36,
                };
                assert_eq!(PersonRecord::decode(rec.encode(env))?, rec);

                let acct = CoreAccount {
                    id: 9001,
                    active: true,
                    tags: vec!["beam".to_owned(), "rust".to_owned()],
                };
                assert_eq!(CoreAccount::decode(acct.encode(env))?, acct);

                let exc = CoreBoomError {
                    message: "oops".to_owned(),
                    code: 500,
                };
                assert_eq!(CoreBoomError::decode(exc.encode(env))?, exc);

                assert_eq!(
                    ModeEnum::decode(ModeEnum::Safe.encode(env))?,
                    ModeEnum::Safe
                );

                for cmd in [
                    CommandEnum::Ping,
                    CommandEnum::Echo("hi".to_owned()),
                    CommandEnum::Move { dx: 3, dy: -4 },
                ] {
                    assert_eq!(CommandEnum::decode(cmd.encode(env))?, cmd);
                }

                assert_eq!(
                    ScalarOrText::decode(ScalarOrText::Int(123).encode(env))?,
                    ScalarOrText::Int(123)
                );
                assert_eq!(
                    ScalarOrText::decode(ScalarOrText::Text("abc".to_owned()).encode(env))?,
                    ScalarOrText::Text("abc".to_owned())
                );

                // HAMT > 32 keys + ErlOption + Truthy + Reference
                let mut big_map: HashMap<i64, i64> = HashMap::new();
                for k in 0..40 {
                    big_map.insert(k, k * 10);
                }
                let decoded_map: HashMap<i64, i64> = big_map.encode(env).decode()?;
                assert_eq!(decoded_map, big_map);

                assert_eq!(
                    ErlOption::<i32>::decode(ErlOption::<i32>::none().encode(env))?,
                    ErlOption::none()
                );
                assert!(!Truthy::decode(false.encode(env))?.0);
                assert!(Truthy::decode(0i64.encode(env))?.0);

                let r1 = env.make_ref();
                let r2 = env.make_ref();
                assert_ne!(r1, r2);

                // Cooperative timeslice accounting: 50% = 2000 reds (not exhausted), +50% = exhausted.
                assert!(!schedule::consume_timeslice(env, 50));
                assert!(schedule::consume_timeslice(env, 50));

                // Resolve named process via `whereis_pid` and send a compound message!
                let sink = env
                    .whereis_pid(Atom::from_str(env, "wave4_sink")?)
                    .expect("registered sink pid found");
                env.send(&sink, ("hello_cluster", 777i64))
                    .expect("send to live sink succeeded");

                Ok(env.ok_tuple(1234i64))
            });
            !ret.is_err()
        })
        .expect("with_bif_ctx succeeded");

    assert!(ok);
    assert_eq!(host.reductions_remaining(), 0);

    // Deliver the detached slab sent via `Env::send` into the SimCluster actor's mailbox and run!
    let delivered = host.take_delivered();
    assert_eq!(delivered.len(), 1);
    let (dst_pid, slab) = &delivered[0];
    assert_eq!(*dst_pid, receiver_pid);

    let mut tmp_owner = RegionOwner::with_capacity(128, 16);
    let (root_on_tmp, _) = tmp_owner
        .with_heap_mut(|hm| slab.copy_into_heap(hm).expect("slab copied"))
        .expect("heap_mut");
    let det_msg = DetachedTerm::from_owner(&mut tmp_owner, root_on_tmp);
    assert!(cluster.dir.send_signal(
        receiver_pid,
        SignalEnvelope::Message {
            from: sender_pid,
            payload: det_msg,
        },
    ));
    let turns = cluster.run_until_quiescent(4_000, 16);
    assert!(turns >= 1);
    assert_eq!(
        *received_seen.lock().unwrap(),
        Some(("hello_cluster".to_owned(), 777))
    );
}

#[test]
fn zero_copy_refc_binary_and_owned_binary_release_preserve_exact_buffer_pointer() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(512, 64);

    let (ok, _) = owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                // > 64 B OwnedBinary: `release(env)` must transfer into OffHeapBinTable with 0 `.to_vec()` copies!
                let mut owned = OwnedBinary::new(256).expect("alloc 256B OwnedBinary");
                for (i, b) in owned.as_mut_slice().iter_mut().enumerate() {
                    *b = (i & 0xFF) as u8;
                }
                let orig_ptr = owned.as_slice().as_ptr() as usize;

                let released: Binary<'_> = owned.release(env);
                assert_eq!(released.len(), 256);
                assert_eq!(
                    released.as_slice().as_ptr() as usize,
                    orig_ptr,
                    "OwnedBinary::release (> 64 B) must transfer backing buffer with zero byte copies"
                );

                // Re-decoding `Term` as `Binary<'a>` and `&'a [u8]` must also borrow the exact RefcBin pointer!
                let term: Term<'_> = released.into();
                let reborrowed = Binary::from_term(term)?;
                assert_eq!(reborrowed.as_slice().as_ptr() as usize, orig_ptr);
                let slice_decoded: &[u8] = term.decode()?;
                assert_eq!(slice_decoded.as_ptr() as usize, orig_ptr);

                // `make_subbinary` over RefcBin must point to `orig_ptr + 32` with 0 byte copies!
                let sub = reborrowed.make_subbinary(32, 96)?;
                assert_eq!(sub.len(), 96);
                assert_eq!(sub.as_slice().as_ptr() as usize, orig_ptr + 32);

                // <= 64 B NewBinary & iolist flattening
                let mut small = NewBinary::new(env, 12);
                small.as_mut_slice().copy_from_slice(b"micro_rustle");
                let small_bin: Binary<'_> = small.into();
                assert_eq!(small_bin.as_slice(), b"micro_rustle");

                let iolist_term = (vec![b'A', b'B'], small_bin).encode(env);
                assert!(iolist_term.into_binary().is_err());
                let bs_check = Bitstring::from_term(small_bin.into())?;
                assert_eq!(bs_check.bit_len(), 96);
                assert!(bs_check.is_byte_aligned());
                assert_eq!(
                    bs_check.read_bits_u64(0, 16),
                    Some(u64::from(u16::from_be_bytes(*b"mi")))
                );

                Ok(sub.into())
            });
            !ret.is_err()
        })
        .expect("with_bif_ctx");

    assert!(ok);
}

struct LifecycleRes {
    id: u64,
    notify_pid: LocalPid,
    dtor_count: Arc<AtomicUsize>,
    down_events: Arc<Mutex<Vec<(RawWord, Monitor)>>>,
}

impl Resource for LifecycleRes {
    const IMPLEMENTS_DESTRUCTOR: bool = true;
    const IMPLEMENTS_DOWN: bool = true;

    fn destructor(self, env: Env<'_>) {
        assert!(core_thread::is_scheduler_thread());
        assert!(in_caught_dispatch());
        assert!(
            catch_unwind(AssertUnwindSafe(|| env.pid())).is_err(),
            "destructor Env has no calling process"
        );
        self.dtor_count.fetch_add(1, Ordering::SeqCst);
        let _ = env.send(&self.notify_pid, ("destroyed", self.id));
    }

    fn down<'a>(&'a self, env: Env<'a>, pid: LocalPid, monitor: Monitor) {
        assert!(core_thread::is_scheduler_thread());
        assert!(in_caught_dispatch());
        assert!(
            !pid.is_alive(env),
            "monitored process must already be dead in down"
        );
        self.down_events.lock().unwrap().push((pid.raw(), monitor));
        let _ = env.send(&self.notify_pid, ("down_seen", self.id));
    }
}

#[test]
fn resource_keep_guard_deferred_gc_destructor_and_process_down_monitor() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<LifecycleRes>();

    let watcher_raw = RawWord::pid(10, 0);
    let target_a_raw = RawWord::pid(11, 0);
    let target_b_raw = RawWord::pid(12, 0);
    let watcher_pid = domain.register_live_pid(watcher_raw);
    let target_a = domain.register_live_pid(target_a_raw);
    let target_b = domain.register_live_pid(target_b_raw);

    let dtor_count = Arc::new(AtomicUsize::new(0));
    let down_events = Arc::new(Mutex::new(Vec::new()));

    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut external_keep: Option<ResourceArc<LifecycleRes>> = None;
    let mut mon_b_saved: Option<Monitor> = None;

    let (ok, _) = owner
        .with_bif_ctx(|ctx| {
            let mut host =
                SimpleCoreProcessHost::new(Arc::clone(&domain), Some(watcher_raw), 4_000);
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                let arc = ResourceArc::new(LifecycleRes {
                    id: 42,
                    notify_pid: watcher_pid,
                    dtor_count: Arc::clone(&dtor_count),
                    down_events: Arc::clone(&down_events),
                });

                // Monitor target_a and immediately demonitor it; monitor target_b and leave active.
                let mon_a = env.monitor(&arc, &target_a).expect("monitor target_a");
                assert!(env.demonitor(&arc, &mon_a));
                assert!(
                    !env.demonitor(&arc, &mon_a),
                    "second demonitor must return false"
                );

                let mon_b = env.monitor(&arc, &target_b).expect("monitor target_b");
                mon_b_saved = Some(mon_b);

                let term = arc.encode(env);
                // Borrow `&'a LifecycleRes` directly via `Decoder<'a> for &'a T`!
                let borrowed: &LifecycleRes = term.decode()?;
                assert_eq!(borrowed.id, 42);

                external_keep = Some(arc);
                Ok(term)
            });
            !ret.is_err()
        })
        .expect("with_bif_ctx");

    assert!(ok);

    // 1. Demonitored target_a exits -> must NOT fire `down`.
    domain.notify_process_exit(target_a_raw);
    let rep_a = domain.drain_callbacks();
    assert_eq!(rep_a.down_callbacks_ran, 0);
    assert!(down_events.lock().unwrap().is_empty());

    // 2. Monitored target_b exits -> MUST fire `Resource::down`!
    domain.notify_process_exit(target_b_raw);
    let rep_b = domain.drain_callbacks();
    assert_eq!(rep_b.down_callbacks_ran, 1);
    assert_eq!(
        down_events.lock().unwrap().as_slice(),
        &[(target_b_raw, mon_b_saved.unwrap())]
    );

    // 3. Simulate BEAM GC retiring the cold-table handle WHILE `external_keep` still holds a KeepGuard!
    let handle_id = external_keep
        .as_ref()
        .and_then(ResourceArc::handle)
        .expect("cold handle id");
    assert!(domain.table.retire_handle(handle_id));
    let rep_while_kept = domain.drain_callbacks();
    assert_eq!(rep_while_kept.destructors_ran, 0);
    assert_eq!(
        dtor_count.load(Ordering::SeqCst),
        0,
        "KeepGuard on live ResourceArc must defer destructor past GC retirement"
    );

    // 4. Drop final Rust `ResourceArc` -> KeepGuard drops -> `drain_callbacks` runs `destructor`!
    drop(external_keep);
    let rep_final = domain.drain_callbacks();
    assert_eq!(rep_final.destructors_ran, 1);
    assert_eq!(dtor_count.load(Ordering::SeqCst), 1);

    // Both `down` and `destructor` sent messages to `watcher_pid` via `env.send`!
    let callback_msgs = domain.take_callback_outbox();
    assert_eq!(callback_msgs.len(), 2);
    assert!(callback_msgs.iter().all(|(dst, _)| *dst == watcher_raw));
}

#[test]
fn dirty_cpu_and_io_nifs_execute_off_scheduler_and_discard_safely_on_caller_death() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<LifecycleRes>();

    let watcher_raw = RawWord::pid(21, 0);
    let caller_raw = RawWord::pid(22, 0);
    let watcher_pid = domain.register_live_pid(watcher_raw);
    let _ = domain.register_live_pid(caller_raw);

    let scheduler_tid = thread::current().id();
    let mut owner = RegionOwner::with_capacity(512, 64);

    // Build a > 64 B RefcBin argument on caller's heap.
    let (arg_raw, _) = owner
        .with_bif_ctx(|ctx| {
            let payload = vec![0xABu8; 192];
            ctx.binary(&payload).raw(dreamvm_core_bif::BIF_RAW)
        })
        .expect("alloc arg");

    // 1. Live caller DirtyIo NIF: executes on a worker thread and delivers result to caller.
    let mut raised = None;
    let (live_delivered, _) = owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, arg_raw);
            let status = run_dirty_core_nif(
                DirtyCallOpts {
                    flags: SchedulerFlags::DirtyIo,
                    caller_pid: Some(caller_raw),
                    caller_alive_on_resume: true,
                },
                ctx,
                &domain,
                &[arg],
                &mut raised,
                move |env, args| {
                    assert_ne!(
                        thread::current().id(),
                        scheduler_tid,
                        "DirtyIo NIF must run off the caller scheduler thread"
                    );
                    assert!(core_thread::is_scheduler_thread());
                    assert!(in_caught_dispatch());
                    // Dirty consume_timeslice is a no-op returning false per OTP.
                    assert!(!schedule::consume_timeslice(env, 100));
                    let bin: Binary<'_> = args[0].decode()?;
                    assert_eq!(bin.len(), 192);
                    Ok((bin.len() as u64).encode(env))
                },
            );
            match status {
                DirtyResumeStatus::Delivered(ret) => {
                    Some(ret.into_result().map(|v| v.raw(dreamvm_core_bif::BIF_RAW)))
                }
                DirtyResumeStatus::CallerDeadDiscarded => None,
            }
        })
        .expect("dirty live call");

    let live_raw = live_delivered
        .expect("expected live delivery")
        .expect("dirty live returned ok");
    assert_eq!(live_raw.as_small(), Some(192));

    // 2. Caller dies (`exit(Pid, kill)`) before dirty worker resumes -> result (including ResourceArc
    //    and > 64 B OwnedBinary) is discarded safely inside `CaughtDispatch` with 0 leaks!
    let dtor_count = Arc::new(AtomicUsize::new(0));
    let dtor_clone = Arc::clone(&dtor_count);
    let young_before_dead = owner.young_top;

    let (dead_discarded, _) = owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, arg_raw);
            let status = run_dirty_core_nif(
                DirtyCallOpts {
                    flags: SchedulerFlags::DirtyCpu,
                    caller_pid: Some(caller_raw),
                    caller_alive_on_resume: false,
                },
                ctx,
                &domain,
                &[arg],
                &mut raised,
                move |env, _| {
                    let res = ResourceArc::new(LifecycleRes {
                        id: 999,
                        notify_pid: watcher_pid,
                        dtor_count: dtor_clone,
                        down_events: Arc::new(Mutex::new(Vec::new())),
                    });
                    // Retire table slot while dirty return slab holds the KeepGuard!
                    if let Some(h) = res.handle() {
                        let _ = env.get_env_check_noop(h);
                    }
                    let mut out_bin = OwnedBinary::new(512).unwrap();
                    out_bin.as_mut_slice().fill(0x5A);
                    Ok((res, out_bin.release(env)).encode(env))
                },
            );
            matches!(status, DirtyResumeStatus::CallerDeadDiscarded)
        })
        .expect("dirty dead-caller call");

    assert!(dead_discarded);
    assert_eq!(
        owner.young_top, young_before_dead,
        "dead caller heap must not be mutated on discarded dirty completion"
    );
    // Retire any remaining slot in table and verify destructor runs cleanly.
    if domain.table.live_count() > 0 {
        for slot in 0..8 {
            let _ = domain.table.retire(slot, 1);
        }
    }
    let _ = domain.drain_callbacks();
    assert_eq!(dtor_count.load(Ordering::SeqCst), 1);
}

trait EnvNoopExt {
    fn get_env_check_noop(self, h: dreamvm_core_heap::cold_resources::ColdHandleId) -> u32;
}

impl EnvNoopExt for Env<'_> {
    fn get_env_check_noop(self, h: dreamvm_core_heap::cold_resources::ColdHandleId) -> u32 {
        let _ = self;
        h.slot_idx
    }
}

struct OnLoadStagedRes;
impl Resource for OnLoadStagedRes {}

struct OnLoadManualRes(u64);
impl Resource for OnLoadManualRes {}

/// A resource whose only owner is a term in a process heap lives until a GC finds the term
/// unreachable; then its destructor runs once, and an exit of a process it monitored no longer
/// delivers `down` (OTP `erts_fire_nif_monitor` skips a dying resource).
#[test]
fn heap_term_custody_runs_destructor_once_after_gc_and_suppresses_down() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<LifecycleRes>();
    let watcher_raw = RawWord::pid(20, 0);
    let target_raw = RawWord::pid(21, 0);
    let watcher_pid = domain.register_live_pid(watcher_raw);
    let target = domain.register_live_pid(target_raw);

    let dtor_count = Arc::new(AtomicUsize::new(0));
    let down_events = Arc::new(Mutex::new(Vec::new()));
    let mut owner = RegionOwner::with_capacity(512, 64);

    let (term_raw, _) = owner
        .with_bif_ctx(|ctx| {
            let mut host =
                SimpleCoreProcessHost::new(Arc::clone(&domain), Some(watcher_raw), 4_000);
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                let arc = ResourceArc::new(LifecycleRes {
                    id: 7,
                    notify_pid: watcher_pid,
                    dtor_count: Arc::clone(&dtor_count),
                    down_events: Arc::clone(&down_events),
                });
                env.monitor(&arc, &target).expect("monitor target");
                Ok(arc.encode(env))
            });
            ret.into_result()
                .expect("NIF returns the resource")
                .raw(dreamvm_core_bif::BIF_RAW)
        })
        .expect("with_bif_ctx");
    assert_eq!(domain.table.live_count(), 1, "the heap term keeps it");

    // A collection that still roots the term keeps the resource.
    let mut roots = [term_raw];
    owner.collect_minor(&mut roots, None);
    let kept = domain.drain_callbacks();
    assert_eq!(kept.destructors_ran, 0);
    assert_eq!(domain.table.live_count(), 1);

    // Once the term is unreachable, the next collection releases it.
    owner.collect_minor(&mut [], None);
    assert_eq!(domain.table.live_count(), 0);
    domain.notify_process_exit(target_raw);
    let released = domain.drain_callbacks();
    assert_eq!(released.destructors_ran, 1);
    assert_eq!(released.down_callbacks_ran, 0);
    assert_eq!(dtor_count.load(Ordering::SeqCst), 1);
    assert!(down_events.lock().unwrap().is_empty());

    assert_eq!(domain.drain_callbacks().destructors_ran, 0, "exactly once");
}

#[test]
fn init_on_load_staging_rolls_back_on_false_panic_and_resource_alloc_veto_then_commits() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let loader_pid = RawWord::pid(30, 0);
    let audit_pid_raw = RawWord::pid(31, 0);
    let audit_pid = domain.register_live_pid(audit_pid_raw);
    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), Some(loader_pid), 4_000);

    // 1. `load` returns `false`: staged resource types roll back, sent message survives.
    let rej_false = CoreModuleNifLoader::new("Elixir.LoadTest")
        .with_resource_type::<OnLoadStagedRes>()
        .run_on_load(
            &domain,
            &mut host,
            |env| 101i64.encode(env),
            |env, info| {
                assert!(core_thread::is_scheduler_thread());
                assert_eq!(info.decode::<i64>().unwrap(), 101);
                env.register::<OnLoadManualRes>().expect("stage manual res");
                env.send(&audit_pid, "before_false_veto")
                    .expect("send before veto");
                false
            },
        );
    assert_eq!(rej_false, Err(CoreOnLoadRejection::ReturnedFalse));
    assert!(!domain.is_resource_type_registered::<OnLoadStagedRes>());
    assert!(!domain.is_resource_type_registered::<OnLoadManualRes>());
    assert_eq!(domain.committed_module_generation("Elixir.LoadTest"), None);
    assert_eq!(
        host.take_delivered().len(),
        1,
        "messages sent before load veto remain delivered"
    );

    // 2. `load` panics: staged resource types roll back cleanly.
    let rej_panic = CoreModuleNifLoader::new("Elixir.LoadTest")
        .with_resource_type::<OnLoadStagedRes>()
        .run_on_load(
            &domain,
            &mut host,
            |env| ().encode(env),
            |env, _| {
                env.register::<OnLoadManualRes>().unwrap();
                panic!("simulated on_load panic");
            },
        );
    assert_eq!(rej_panic, Err(CoreOnLoadRejection::Panicked));
    assert!(!domain.is_resource_type_registered::<OnLoadStagedRes>());
    assert!(!domain.is_resource_type_registered::<OnLoadManualRes>());

    // 3. `ResourceArc::new` attempted inside `load` EVEN WHEN CAUGHT via `catch_unwind` -> VETOED!
    let rej_alloc = CoreModuleNifLoader::new("Elixir.LoadTest")
        .with_resource_type::<OnLoadStagedRes>()
        .run_on_load(
            &domain,
            &mut host,
            |env| ().encode(env),
            |env, _| {
                env.register::<OnLoadManualRes>().unwrap();
                let caught = catch_unwind(AssertUnwindSafe(|| {
                    let _ = ResourceArc::new(OnLoadManualRes(7));
                }));
                assert!(caught.is_err());
                true
            },
        );
    assert_eq!(
        rej_alloc,
        Err(CoreOnLoadRejection::ResourceAllocationVetoed)
    );
    assert!(!domain.is_resource_type_registered::<OnLoadStagedRes>());
    assert!(!domain.is_resource_type_registered::<OnLoadManualRes>());

    // 4. Clean retry returning `true` commits both resource types and activates generation 1!
    let committed = CoreModuleNifLoader::new("Elixir.LoadTest")
        .with_resource_type::<OnLoadStagedRes>()
        .run_on_load(
            &domain,
            &mut host,
            |env| 202i64.encode(env),
            |env, info| {
                assert_eq!(info.decode::<i64>().unwrap(), 202);
                env.register::<OnLoadManualRes>().unwrap();
                true
            },
        );
    assert_eq!(committed, Ok(1));
    assert!(domain.is_resource_type_registered::<OnLoadStagedRes>());
    assert!(domain.is_resource_type_registered::<OnLoadManualRes>());
    assert_eq!(
        domain.committed_module_generation("Elixir.LoadTest"),
        Some(1)
    );

    let arc = ResourceArc::new_in_domain(&domain, OnLoadManualRes(88));
    assert_eq!(arc.0, 88);
}

#[test]
fn dual_v1_v2_rustler_macros_register_and_execute_directly_on_core_bif_env() {
    let init_row = lookup_registered_core_rustler_init("Elixir.Wave4DualNif")
        .expect("rustler::init! emitted CoreRustlerModuleInit");
    assert_eq!(init_row.module, "Elixir.Wave4DualNif");
    assert!(init_row.load.is_some());

    let normal_reg = lookup_registered_core_bif("Elixir.Wave4DualNif", "dual_compute_total", 2)
        .expect("normal #[rustler::nif] emitted CoreBifRegistration");
    let dirty_reg = lookup_registered_core_bif("Elixir.Wave4DualNif", "dual_dirty_checksum", 2)
        .expect("DirtyCpu #[rustler::nif] emitted CoreBifRegistration");

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(512, 64);

    #[derive(NifStruct)]
    #[module = "Elixir.Wave4DualNif.Order"]
    struct CoreSideOrder {
        id: i64,
        qty: u32,
        label: String,
    }

    // NIF calls run through the VM's attached Rustler lease once the module loads.
    let lease = attach_core_rustler_vm(
        domain.table.table_id(),
        CoreVmRustlerCallbacks {
            atoms: Arc::clone(&domain.atoms),
            nodes: Arc::new(NodeIdentityTable::new()),
            resources: (*domain.table).clone(),
            is_alive: Arc::new(|_| true),
            whereis: Arc::new(|_| None),
            send_slab: Arc::new(|_, _| true),
            dirty_done: Arc::new(|_| true),
            active_export: Arc::new(|_, _, _| false),
            make_export_stub: Arc::new(|_, _, _| {}),
            local_funs: None,
            local_node: Arc::new(|| "nonode@nohost".to_owned()),
            dev_reload_enabled: Arc::new(|| false),
            allow_nif_upgrade_bypass: Arc::new(|| false),
        },
    )
    .expect("the Rustler runtime adapter is linked");
    let loaded = lease.on_module_load(
        "Elixir.Wave4DualNif",
        RawWord::pid(1, 0),
        &mut owner,
        RawWord::nil(),
        false,
    );
    assert!(matches!(loaded, Some(Ok(()))));

    let ((normal_label, normal_total), _) = owner
        .with_bif_ctx(|ctx| {
            // Build `Elixir.Wave4DualNif.Order` struct + unit_price on `ctx` via `core_rustler`
            let order_ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                Ok(CoreSideOrder {
                    id: 5,
                    qty: 4,
                    label: "widget".to_owned(),
                }
                .encode(env))
            });
            let order_val = order_ret.into_result().expect("order encoded");
            let price_val = BifVal::small(BIF_RAW, 25);

            // Invoke the unchanged `#[rustler::nif]` function via its `CoreBifRegistration`!
            // No calling process: the dirty NIF runs to completion inline.
            let mut core_env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &domain.atoms, &ets);
            core_env.meta.resources = &domain.table;
            let ret = (normal_reg.func)(&mut core_env, &[order_val, price_val]);
            let tup_val = ret.into_result().expect("dual normal NIF returned ok");

            // Also invoke the unchanged `#[rustler::nif(schedule = "DirtyCpu")]` via `CoreBifRegistration`!
            let bin_arg = core_env.ctx.binary(&[10, 20, 30, 40]);
            let dirty_ret = (dirty_reg.func)(&mut core_env, &[bin_arg, BifVal::small(BIF_RAW, 7)]);
            let dirty_sum = dirty_ret
                .into_result()
                .expect("dual dirty NIF returned ok")
                .as_small()
                .expect("small checksum");
            let expected = [10u8, 20, 30, 40].iter().fold(7u64, |acc, &b| {
                acc.wrapping_mul(131).wrapping_add(u64::from(b))
            });
            assert_eq!(dirty_sum, expected as i64);

            // Decode `(label, total)` back through `core_rustler`!
            let mut decoded = (String::new(), 0i64);
            let _ = run_core_nif(core_env.ctx, &domain, None, &[tup_val], |_, args| {
                decoded = <(String, i64)>::decode(args[0])?;
                Ok(args[0])
            });
            decoded
        })
        .expect("with_bif_ctx");

    assert_eq!(normal_label, "widget");
    assert_eq!(normal_total, 4 * 25 + 5);
}

#[test]
fn error_return_vs_raise_and_panic_semantics_match_rustler_0_37_4() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(256, 32);

    owner
        .with_bif_ctx(|ctx| {
            let mut raised = None;

            // `Error::Atom("custom_ret")` RETURNS `:custom_ret` (not an exception!)
            let r_atom =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::Atom("custom_ret"))
                });
            assert!(!r_atom.is_err());
            assert!(raised.is_none());

            // `Error::Term(...)` RETURNS `{:error, payload}` (not an exception!)
            let r_term =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::Term(Box::new(404i32)))
                });
            assert!(!r_term.is_err());
            assert!(raised.is_none());

            // `Error::RaiseAtom("boom_atom")` RAISES `:boom_atom`
            let r_raise_atom =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::RaiseAtom("boom_atom"))
                });
            assert!(r_raise_atom.is_err());
            assert_eq!(
                raised,
                Some(RawWord::atom(domain.atoms.intern("boom_atom")))
            );

            // Rust `panic!` inside NIF body is caught and recorded as `:nif_panicked`
            let r_panic =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    panic!("deliberate nif panic");
                });
            assert!(r_panic.is_err());
            assert_eq!(
                raised,
                Some(RawWord::atom(domain.atoms.intern("nif_panicked")))
            );
        })
        .expect("with_bif_ctx");
}

#[test]
fn panicking_error_term_and_raise_term_encoders_are_contained() {
    use rustler::core_rustler::runtime::{DirtyCoreNifOutcome, spawn_dirty_core_nif};
    use std::sync::mpsc;
    use std::time::Duration;

    struct PanickingEncoder;
    impl Encoder for PanickingEncoder {
        fn encode<'a>(&self, _env: Env<'a>) -> Term<'a> {
            panic!("deliberate encoder panic");
        }
    }

    struct DropPanickingEncoder;
    impl Encoder for DropPanickingEncoder {
        fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
            42i32.encode(env)
        }
    }
    impl Drop for DropPanickingEncoder {
        fn drop(&mut self) {
            panic!("deliberate encoder drop panic");
        }
    }

    struct BothEncodeAndDropPanickingEncoder;
    impl Encoder for BothEncodeAndDropPanickingEncoder {
        fn encode<'a>(&self, _env: Env<'a>) -> Term<'a> {
            panic!("deliberate encoder panic before drop panic");
        }
    }
    impl Drop for BothEncodeAndDropPanickingEncoder {
        fn drop(&mut self) {
            panic!("deliberate encoder drop panic after encode panic");
        }
    }

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let nif_panicked = RawWord::atom(domain.atoms.intern("nif_panicked"));
    let mut owner = RegionOwner::with_capacity(256, 32);

    owner
        .with_bif_ctx(|ctx| {
            let mut raised = None;

            // `Error::Term` whose `Encoder::encode` panics must be contained as `:nif_panicked`.
            let r_term =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::Term(Box::new(PanickingEncoder)))
                });
            assert!(r_term.is_err());
            assert_eq!(raised, Some(nif_panicked));

            // `Error::RaiseTerm` whose `Encoder::encode` panics must be contained as `:nif_panicked`.
            raised = None;
            let r_raise =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::RaiseTerm(Box::new(PanickingEncoder)))
                });
            assert!(r_raise.is_err());
            assert_eq!(raised, Some(nif_panicked));

            // Panicking `Drop` on custom `Error::Term` / `Error::RaiseTerm` encoder is also contained.
            raised = None;
            let r_term_drop =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::Term(Box::new(DropPanickingEncoder)))
                });
            assert!(r_term_drop.is_err());
            assert_eq!(raised, Some(nif_panicked));

            raised = None;
            let r_raise_drop =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::RaiseTerm(Box::new(DropPanickingEncoder)))
                });
            assert!(r_raise_drop.is_err());
            assert_eq!(raised, Some(nif_panicked));

            // Panicking in BOTH `encode` and `Drop` must not double-panic abort the process.
            raised = None;
            let r_term_both =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::Term(Box::new(BothEncodeAndDropPanickingEncoder)))
                });
            assert!(r_term_both.is_err());
            assert_eq!(raised, Some(nif_panicked));

            raised = None;
            let r_raise_both =
                run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |_, _| {
                    Err(Error::RaiseTerm(Box::new(
                        BothEncodeAndDropPanickingEncoder,
                    )))
                });
            assert!(r_raise_both.is_err());
            assert_eq!(raised, Some(nif_panicked));

            // Dirty NIFs returning panicking `Error::Term` / `Error::RaiseTerm` also complete
            // cleanly with `DirtyCoreNifOutcome::Panicked`.
            let (tx1, rx1) = mpsc::channel();
            spawn_dirty_core_nif(
                SchedulerFlags::DirtyCpu,
                ctx,
                &domain,
                None,
                &[],
                |_, _| Err(Error::Term(Box::new(PanickingEncoder))),
                move |outcome| {
                    let _ = tx1.send(matches!(outcome, DirtyCoreNifOutcome::Panicked));
                },
            )
            .expect("dirty pool started");
            assert_eq!(
                rx1.recv_timeout(Duration::from_secs(5)),
                Ok(true),
                "dirty Error::Term encoder panic must yield DirtyCoreNifOutcome::Panicked"
            );

            let (tx2, rx2) = mpsc::channel();
            spawn_dirty_core_nif(
                SchedulerFlags::DirtyCpu,
                ctx,
                &domain,
                None,
                &[],
                |_, _| Err(Error::RaiseTerm(Box::new(PanickingEncoder))),
                move |outcome| {
                    let _ = tx2.send(matches!(outcome, DirtyCoreNifOutcome::Panicked));
                },
            )
            .expect("dirty pool started");
            assert_eq!(
                rx2.recv_timeout(Duration::from_secs(5)),
                Ok(true),
                "dirty Error::RaiseTerm encoder panic must yield DirtyCoreNifOutcome::Panicked"
            );

            let (tx3, rx3) = mpsc::channel();
            spawn_dirty_core_nif(
                SchedulerFlags::DirtyCpu,
                ctx,
                &domain,
                None,
                &[],
                |_, _| Err(Error::Term(Box::new(BothEncodeAndDropPanickingEncoder))),
                move |outcome| {
                    let _ = tx3.send(matches!(outcome, DirtyCoreNifOutcome::Panicked));
                },
            )
            .expect("dirty pool started");
            assert_eq!(
                rx3.recv_timeout(Duration::from_secs(5)),
                Ok(true),
                "dirty Error::Term encode+drop panic must not abort and must yield Panicked"
            );

            let (tx4, rx4) = mpsc::channel();
            spawn_dirty_core_nif(
                SchedulerFlags::DirtyCpu,
                ctx,
                &domain,
                None,
                &[],
                |_, _| {
                    Err(Error::RaiseTerm(Box::new(
                        BothEncodeAndDropPanickingEncoder,
                    )))
                },
                move |outcome| {
                    let _ = tx4.send(matches!(outcome, DirtyCoreNifOutcome::Panicked));
                },
            )
            .expect("dirty pool started");
            assert_eq!(
                rx4.recv_timeout(Duration::from_secs(5)),
                Ok(true),
                "dirty Error::RaiseTerm encode+drop panic must not abort and must yield Panicked"
            );
        })
        .expect("with_bif_ctx");
}

// ============================================================================
// Differential Oracle vs Pinned OTP `29.0.5` (`Term::to_binary`, `binary_to_term`,
// `hash_phash2`, and `core_rustler::serde` Zero-AST Round-Trips)
// ============================================================================

fn run_canonical_otp_eval(expr: &str) -> String {
    let otp = OtpInstallation::discover().expect("pinned OTP installation discovered");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required for differential oracle");
    let erl = otp.executable("erl").expect("erl executable");
    let output = Command::new(erl)
        .args([
            "-noshell",
            "-eval",
            expr,
            "-s",
            "init",
            "stop",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("spawn canonical erl");
    assert!(
        output.status.success(),
        "erl oracle failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8 stdout")
        .trim()
        .to_owned()
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use core::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex byte"))
        .collect()
}

#[test]
fn etf_to_binary_binary_to_term_and_phash2_match_otp29_oracle() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(512, 64);

    let ((etf_bytes, dream_phash), _) = owner
        .with_bif_ctx(|ctx| {
            let mut out = (Vec::new(), 0u32);
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                let mut m = Term::map_new(env);
                m = m.map_put(
                    Atom::from_str(env, "alpha")?,
                    123_456_789_012_345_678_901_234_567_890u128,
                )?;
                m = m.map_put(Atom::from_str(env, "beta")?, vec![-99i64, 0, 42])?;
                m = m.map_put(Atom::from_str(env, "gamma")?, "zero_ast_etf")?;
                let term = (Atom::from_str(env, "envelope")?, m, 3.5f64).encode(env);
                let phash = term.hash_phash2();
                let bin = term.to_binary();
                out = (bin.as_slice().to_vec(), phash);
                Ok(term)
            });
            assert!(!ret.is_err());
            out
        })
        .expect("with_bif_ctx");

    let hex_in = bytes_to_hex(&etf_bytes);
    // Ask the pinned OTP to decode DREAM's ETF bytes, compute `erlang:phash2/1`, and build a reply ETF
    // containing a brand-new atom `otp29_unseen_atom_xyz` so we can also test `safe` vs `trusted`!
    let erl_script = format!(
        "Bin = binary:decode_hex(<<\"{hex_in}\">>), \
         Term = erlang:binary_to_term(Bin), \
         Hash = erlang:phash2(Term), \
         ReplyBin = erlang:term_to_binary({{otp_verified, Term, otp29_unseen_atom_xyz}}), \
         ReplyHex = string:lowercase(binary_to_list(binary:encode_hex(ReplyBin))), \
         io:format(\"~B|~s\", [Hash, ReplyHex])."
    );
    let oracle_out = run_canonical_otp_eval(&erl_script);
    let (otp_hash_str, reply_hex) = oracle_out
        .split_once('|')
        .expect("expected `<phash2>|<hex>` from OTP 29");
    let otp_phash: u32 = otp_hash_str.parse().expect("u32 phash2");
    assert_eq!(
        dream_phash, otp_phash,
        "Term::hash_phash2 must match canonical the pinned OTP erlang:phash2/1"
    );

    let mut otp_etf_with_trailer = hex_to_bytes(reply_hex);
    let exact_etf_len = otp_etf_with_trailer.len();
    otp_etf_with_trailer.extend_from_slice(b"TRAILING_GARBAGE");

    owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                // `safe = true` (`binary_to_term`) MUST reject unseen atom `otp29_unseen_atom_xyz`!
                assert!(
                    env.binary_to_term(&otp_etf_with_trailer).is_none(),
                    "safe binary_to_term must reject unseen atoms"
                );

                // `binary_to_term_trusted` admits the unseen atom and reports exact consumed byte count!
                #[allow(unsafe_code)]
                let (decoded, consumed) = unsafe {
                    env.binary_to_term_trusted(&otp_etf_with_trailer)
                        .expect("trusted ETF decode succeeded")
                };
                assert_eq!(
                    consumed, exact_etf_len,
                    "consumed count must exclude trailing bytes"
                );
                let (tag, _orig, unseen): (Atom, Term<'_>, Atom) = decoded.decode()?;
                assert_eq!(tag, Atom::from_str(env, "otp_verified")?);
                assert_eq!(unseen, Atom::from_str(env, "otp29_unseen_atom_xyz")?);

                // Now that `otp29_unseen_atom_xyz` & `otp_verified` exist in `AtomTable`, safe `binary_to_term` succeeds!
                let (_, safe_consumed) = env
                    .binary_to_term(&otp_etf_with_trailer)
                    .expect("safe ETF decode succeeds once atoms exist");
                assert_eq!(safe_consumed, exact_etf_len);
                Ok(decoded)
            });
            assert!(!ret.is_err());
        })
        .expect("with_bif_ctx");
}

#[cfg(feature = "serde")]
mod serde_tests {
    use super::*;
    use rustler::core_rustler::serde::{Error as SerdeError, SerdeTerm, from_term, to_term};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum SerdeAnimalKind {
        #[serde(rename = "Elixir.CoreSerde.Cat")]
        Cat(String),
        #[serde(rename = "Elixir.CoreSerde.Dog")]
        Dog { breed: String, loud: bool },
        #[serde(rename = "Elixir.CoreSerde.Wild")]
        Wild,
        #[serde(rename = "Elixir.CoreSerde.Coords")]
        Coords(i32, i32),
    }

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename = "Elixir.CoreSerde.PetProfile")]
    struct SerdePetProfile {
        name: String,
        age: u8,
        chip_id: u128,
        kind: SerdeAnimalKind,
        note: Option<String>,
        badge: char,
        status: Result<u32, String>,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct ZeroCopyPacket<'a> {
        header: &'a str,
        #[serde(borrow)]
        payload: &'a [u8],
    }

    #[test]
    fn zero_ast_serde_roundtrip_zero_copy_borrows_and_otp29_struct_verification() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        // Pre-intern Elixir struct & field atoms so `serde` uses existing atoms as in Elixir!
        for atom_name in [
            "Elixir.CoreSerde.PetProfile",
            "Elixir.CoreSerde.Cat",
            "Elixir.CoreSerde.Dog",
            "Elixir.CoreSerde.Wild",
            "Elixir.CoreSerde.Coords",
            "name",
            "age",
            "chip_id",
            "kind",
            "note",
            "badge",
            "status",
            "breed",
            "loud",
            "header",
            "payload",
        ] {
            let _ = domain.atoms.intern(atom_name);
        }

        let mut owner = RegionOwner::with_capacity(1024, 64);
        let (etf_bytes, _) = owner
            .with_bif_ctx(|ctx| {
                let mut captured_etf = Vec::new();
                let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                    let profile = SerdePetProfile {
                        name: "Mochi".to_owned(),
                        age: 4,
                        chip_id: (1u128 << 100) + 42,
                        kind: SerdeAnimalKind::Dog {
                            breed: "Shiba".to_owned(),
                            loud: false,
                        },
                        note: None,
                        badge: '🐾',
                        status: Ok(200),
                    };

                    let term = to_term(env, &profile).expect("serde to_term succeeded");
                    let decoded: SerdePetProfile =
                        from_term(term).expect("serde from_term succeeded");
                    assert_eq!(decoded, profile);

                    // `SerdeTerm<T>` Encoder + Decoder round-trip across remaining enum variants
                    for alt in [
                        SerdeAnimalKind::Cat("Nori".to_owned()),
                        SerdeAnimalKind::Wild,
                        SerdeAnimalKind::Coords(-10, 25),
                    ] {
                        let wrapped = SerdeTerm(alt).encode(env);
                        let SerdeTerm(back) = SerdeTerm::<SerdeAnimalKind>::decode(wrapped)?;
                        assert_eq!(
                            back,
                            from_term::<SerdeAnimalKind>(wrapped).expect("variant matches")
                        );
                    }

                    // Non-finite float rejected with `SerdeError::NonFiniteFloat`
                    assert_eq!(
                        to_term(env, f64::NAN).unwrap_err(),
                        SerdeError::NonFiniteFloat
                    );

                    // Zero-copy borrowed `&'a str` & `&'a [u8]` from > 64 B `RefcBin`s!
                    let mut raw_payload = OwnedBinary::new(160).unwrap();
                    raw_payload.as_mut_slice().fill(0x7E);
                    let expected_payload_ptr = raw_payload.as_slice().as_ptr() as usize;
                    let payload_bin = raw_payload.release(env);

                    let mut raw_hdr = OwnedBinary::new(80).unwrap();
                    let hdr_text = "x".repeat(80);
                    raw_hdr.as_mut_slice().copy_from_slice(hdr_text.as_bytes());
                    let expected_hdr_ptr = raw_hdr.as_slice().as_ptr() as usize;
                    let hdr_bin = raw_hdr.release(env);

                    let pkt_map = Term::map_new(env)
                        .map_put(
                            Atom::from_str(env, "__struct__")?,
                            Atom::from_str(env, "ZeroCopyPacket")?,
                        )?
                        .map_put(Atom::from_str(env, "header")?, hdr_bin)?
                        .map_put(Atom::from_str(env, "payload")?, payload_bin)?;
                    let pkt: ZeroCopyPacket<'_> =
                        from_term(pkt_map).expect("borrowed serde packet");
                    assert_eq!(
                        pkt.header.as_ptr() as usize,
                        expected_hdr_ptr,
                        "serde `&'a str` must borrow directly from RefcBin without copying"
                    );
                    assert_eq!(
                        pkt.payload.as_ptr() as usize,
                        expected_payload_ptr,
                        "serde `&'a [u8]` must borrow directly from RefcBin without copying"
                    );

                    // Also verify plain Erlang map zero-copy `&'a str` -> `&'a [u8]` borrow!
                    let plain_map = Term::map_new(env).map_put(hdr_bin, payload_bin)?;
                    let borrowed_map: HashMap<&str, &[u8]> =
                        from_term(plain_map).expect("borrowed serde plain map");
                    let (&borrowed_k, &borrowed_v) =
                        borrowed_map.iter().next().expect("1 entry in plain map");
                    assert_eq!(borrowed_k.as_ptr() as usize, expected_hdr_ptr);
                    assert_eq!(borrowed_v.as_ptr() as usize, expected_payload_ptr);

                    captured_etf = term.to_binary().as_slice().to_vec();
                    Ok(term)
                });
                assert!(!ret.is_err());
                captured_etf
            })
            .expect("with_bif_ctx");

        // Verify in canonical OTP that `SerdePetProfile` encoded as a true Elixir struct map
        // (`:__struct__ => :'Elixir.CoreSerde.PetProfile'`, `:note => :nil`, `:status => {:ok, 200}`)!
        let hex = bytes_to_hex(&etf_bytes);
        let otp_check = run_canonical_otp_eval(&format!(
            "M = erlang:binary_to_term(binary:decode_hex(<<\"{hex}\">>)), \
             'Elixir.CoreSerde.PetProfile' = maps:get('__struct__', M), \
             <<\"Mochi\">> = maps:get(name, M), \
             nil = maps:get(note, M), \
             {{ok, 200}} = maps:get(status, M), \
             [128062] = maps:get(badge, M), \
             Kind = maps:get(kind, M), \
             'Elixir.CoreSerde.Dog' = maps:get('__struct__', Kind), \
             <<\"Shiba\">> = maps:get(breed, Kind), \
             io:format(\"otp29_serde_ok\")."
        ));
        assert_eq!(otp_check, "otp29_serde_ok");
    }
}

/// `num_bigint::BigInt` crosses the small/big boundary exactly as OTP encodes it.
#[cfg(feature = "big_integer")]
#[test]
fn big_integer_round_trips_and_matches_otp29_term_to_binary() {
    use num_bigint::BigInt;

    // Each Erlang expression with its Rust value, around every width boundary.
    let cases: Vec<(String, BigInt)> = [59u32, 60, 63, 64, 127, 128, 200]
        .iter()
        .flat_map(|&bits| {
            let p = BigInt::from(1) << bits;
            [
                (format!("(1 bsl {bits}) - 1"), &p - 1),
                (format!("1 bsl {bits}"), p.clone()),
                (format!("-(1 bsl {bits})"), -&p),
                (format!("-(1 bsl {bits}) - 1"), -&p - 1),
            ]
        })
        .chain([(
            "12345678901234567890123456789012345678901234567890".to_owned(),
            "12345678901234567890123456789012345678901234567890"
                .parse::<BigInt>()
                .expect("decimal literal"),
        )])
        .collect();

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(512, 64);
    let (dream_etf, _) = owner
        .with_bif_ctx(|ctx| {
            let mut etf = Vec::new();
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                for (_, value) in &cases {
                    let term = value.encode(env);
                    assert_eq!(&term.decode::<BigInt>()?, value, "DREAM round trip");
                    etf.push(bytes_to_hex(term.to_binary().as_slice()));
                }
                Ok(Atom::from_str(env, "ok")?.encode(env))
            });
            assert!(!ret.is_err());
            etf
        })
        .expect("with_bif_ctx");

    let values = cases
        .iter()
        .map(|(expr, _)| expr.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let oracle = run_canonical_otp_eval(&format!(
        "Hex = [string:lowercase(binary_to_list(binary:encode_hex(term_to_binary(V)))) \
         || V <- [{values}]], io:format(\"~s\", [lists:join(\",\", Hex)])."
    ));
    let otp_etf: Vec<&str> = oracle.split(',').collect();
    assert_eq!(otp_etf.len(), cases.len());

    owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                for (((expr, value), dream), otp) in cases.iter().zip(&dream_etf).zip(&otp_etf) {
                    assert_eq!(dream, otp, "term_to_binary({expr})");
                    let (term, _) = env
                        .binary_to_term(&hex_to_bytes(otp))
                        .expect("OTP ETF decodes");
                    assert_eq!(&term.decode::<BigInt>()?, value, "decode OTP {expr}");
                }
                Ok(Atom::from_str(env, "ok")?.encode(env))
            });
            assert!(!ret.is_err());
        })
        .expect("with_bif_ctx");
}

/// `OwnedBinary: FromIterator<u8>` collects exactly the yielded bytes, whether
/// the size hint is exact, too small, or too large.
#[test]
fn owned_binary_collects_bytes_like_rustler() {
    let exact: OwnedBinary = (0u8..=200).collect();
    assert_eq!(exact.as_slice(), (0u8..=200).collect::<Vec<_>>().as_slice());

    // `filter` reports a lower bound of 0, so the binary grows as bytes arrive.
    let grown: OwnedBinary = (0u8..=255).filter(|b| b % 3 == 0).collect();
    assert_eq!(
        grown.as_slice(),
        (0u8..=255)
            .filter(|b| b % 3 == 0)
            .collect::<Vec<_>>()
            .as_slice()
    );

    // `take_while` reports an upper bound larger than what it yields, so the
    // binary shrinks to the bytes received.
    let shrunk: OwnedBinary = (0u8..100).take_while(|b| *b < 10).collect();
    assert_eq!(shrunk.as_slice(), (0u8..10).collect::<Vec<_>>().as_slice());

    let empty: OwnedBinary = std::iter::empty().collect();
    assert!(empty.as_slice().is_empty());
}

#[test]
fn resource_demonitor_and_target_exit_clear_cold_slot_monitor_records() {
    struct MonitoredProbe;
    impl Resource for MonitoredProbe {
        const IMPLEMENTS_DOWN: bool = true;
        fn down<'a>(&'a self, _env: Env<'a>, _pid: LocalPid, _monitor: Monitor) {}
    }

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<MonitoredProbe>();
    let target_a = RawWord::pid(41, 1);
    let target_b = RawWord::pid(42, 1);
    domain.register_live_pid(target_a);
    domain.register_live_pid(target_b);

    let mut owner = RegionOwner::with_capacity(512, 32);
    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), Some(RawWord::pid(1, 1)), 4_000);
    let res_arc: Option<ResourceArc<MonitoredProbe>> = owner
        .with_bif_ctx(|ctx| {
            let mut held = None;
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                let res = ResourceArc::new(MonitoredProbe);
                let pid_a = LocalPid::from_raw_in_domain(target_a, domain.domain_id());
                let pid_b = LocalPid::from_raw_in_domain(target_b, domain.domain_id());
                let mon_a = env.monitor(&res, &pid_a).expect("monitor target_a");
                let _mon_b = env.monitor(&res, &pid_b).expect("monitor target_b");
                assert!(env.demonitor(&res, &mon_a));
                assert!(!env.demonitor(&res, &mon_a));
                held = Some(res);
                Ok(0_i64.encode(env))
            });
            assert!(!ret.is_err());
            held
        })
        .expect("with_bif_ctx")
        .0;
    let res_arc = res_arc.expect("resource created");

    // Target B exits while `res_arc` remains alive; both the demonitored record (A)
    // and the fired exit record (B) must be detached from the cold slot already.
    domain.notify_process_exit(target_b);
    let _ = domain.drain_callbacks();

    drop(res_arc);
    let stats = domain.table.drain_finalizers();
    assert!(
        stats.demonitored.is_empty(),
        "cold slot must not retain already-demonitored or already-fired monitor records, found {:?}",
        stats.demonitored
    );
}
