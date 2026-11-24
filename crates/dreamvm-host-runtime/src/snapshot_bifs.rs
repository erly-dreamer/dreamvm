#![forbid(unsafe_code)]

//! Observability & native introspection BIFs:
//! - `dreamvm:snapshot/1`: live bounded CBOR VM snapshot sharing the `erly_crashdump::cbor::CrashDump` schema.
//! - `dreamvm:incident_info/1`: retrieve a crash-frozen [`dreamvm_core_actor::IncidentRecord`] by `IncidentId`.
//! - `dreamvm_native:info/0,1`: rich native process introspection (`OriginAlloc` `rust_heap_bytes`,
//!   `vm_heap_bytes`, `suspend_point`, `held_resources`, and grouped cohort summaries).
//! - `dreamvm_native:resource_info/0,1`: live counts and `leaked_destructors` per resource label.

use std::collections::BTreeMap;

use dreamvm_core_actor::{IncidentId, NativeKind, NativePending, NativeProcess};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_exec::snapshot_cbor::{
    SnapshotOptions, encode_live_snapshot_cbor, format_pid_for_dump,
};
use dreamvm_core_word::RawWord;
use dreamvm_resources::core_resource::CorePid;
use dreamvm_resources::{resource_detailed_info_all, resource_detailed_info_one};
use erly_crashdump::cbor::SnapshotTier;

use crate::native_children::NativeChildHost;

fn crate_banner(kind: NativeKind) -> String {
    let pkg = match kind {
        NativeKind::RustFiber => "dreamvm-fiber",
        _ => "dreamvm-host-runtime",
    };
    format!("{pkg}@{}", env!("CARGO_PKG_VERSION"))
}

fn home_atom(env: &CoreBifEnv<'_, '_, '_>, np: &NativeProcess) -> &'static str {
    if matches!(np.kind, NativeKind::RustFuture) {
        let is_with_proc = NativeChildHost::for_vm(env.atoms)
            .and_then(|host| host.node.core().inner.dir.slot_for_pid(np.pid))
            .and_then(|s| s.initial_call())
            .and_then(|(_, f, _)| env.atoms.resolve(f))
            .as_deref()
            == Some("with_process");
        if is_with_proc {
            return "with_process";
        }
    }
    match np.kind {
        NativeKind::RustHome | NativeKind::RustFuture => "async",
        NativeKind::RustService => "service",
        NativeKind::RustFiber => "fiber",
        NativeKind::RustThread => "thread",
    }
}

const fn suspend_point_atom(pending: NativePending) -> &'static str {
    match pending {
        NativePending::None => "none",
        NativePending::Trap => "beam_reentry",
        NativePending::Await => "await_mailbox",
    }
}

fn type_label(env: &CoreBifEnv<'_, '_, '_>, np: &NativeProcess) -> String {
    match np.type_name {
        Some(atom) => env
            .atoms
            .resolve(atom)
            .unwrap_or_else(|| "unknown".to_string()),
        None => match np.kind {
            NativeKind::RustHome | NativeKind::RustFuture => "async".to_string(),
            NativeKind::RustService => "gen_server".to_string(),
            NativeKind::RustFiber => "fiber".to_string(),
            NativeKind::RustThread => "thread".to_string(),
        },
    }
}

/// `dreamvm_native:info/0`: aggregated live counts, queue depths, and `OriginAlloc`
/// `rust_heap_bytes` grouped by `(crate, type, home)`.
///
/// stability: experimental
fn impl_dreamvm_native_info_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let procs: Vec<NativeProcess> = NativeChildHost::for_vm(env.atoms)
        .map(|host| host.node.core().inner.dir.native_processes())
        .unwrap_or_default();

    #[derive(Default)]
    struct GroupAgg {
        count: u64,
        queue_depth: u64,
        vm_heap_bytes: u64,
        rust_heap_bytes: u64,
        seen_slots: Vec<u16>,
    }

    let mut groups: BTreeMap<(String, String, &'static str), GroupAgg> = BTreeMap::new();
    for np in &procs {
        let krate = crate_banner(np.kind);
        let ty = type_label(env, np);
        let home = home_atom(env, np);
        let agg = groups.entry((krate, ty, home)).or_default();
        agg.count += 1;
        agg.queue_depth += u64::from(np.queue_depth);
        agg.vm_heap_bytes += np.vm_heap_bytes;
        if np.origin_slot != 0 && !agg.seen_slots.contains(&np.origin_slot) {
            agg.seen_slots.push(np.origin_slot);
            agg.rust_heap_bytes += dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64;
        }
    }

    let res = (|| -> Result<RawWord, BifErr> {
        let mut items = Vec::with_capacity(groups.len());
        for ((krate, ty, home), agg) in groups {
            let pairs = [
                (
                    env.intern_atom("crate")?,
                    env.alloc_bytes(krate.as_bytes())?,
                ),
                (env.intern_atom("type")?, env.intern_atom(&ty)?),
                (env.intern_atom("home")?, env.intern_atom(home)?),
                (env.intern_atom("count")?, env.alloc_i64(agg.count as i64)),
                (
                    env.intern_atom("queue_depth")?,
                    env.alloc_i64(agg.queue_depth as i64),
                ),
                (
                    env.intern_atom("vm_heap_bytes")?,
                    env.alloc_i64(agg.vm_heap_bytes as i64),
                ),
                (
                    env.intern_atom("rust_heap_bytes")?,
                    env.alloc_i64(agg.rust_heap_bytes as i64),
                ),
            ];
            items.push(env.alloc_map_from_pairs(&pairs)?);
        }
        env.alloc_proper_list(&items)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm_native:info/1`: detailed per-process native introspection map (`rust_heap_bytes`,
/// `vm_heap_bytes`, `suspend_point`, `held_resources`, `generation`).
///
/// stability: experimental
fn impl_dreamvm_native_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !env.is_pid(arg) {
        return BifRet::err(BifErr::BadArg);
    }
    let procs: Vec<NativeProcess> = NativeChildHost::for_vm(env.atoms)
        .map(|host| host.node.core().inner.dir.native_processes())
        .unwrap_or_default();
    let Some(np) = procs.into_iter().find(|p| p.pid == arg) else {
        return env.ret_atom_str("undefined");
    };
    let ty = type_label(env, &np);
    let home = home_atom(env, &np);
    let krate = crate_banner(np.kind);
    let rust_bytes = dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64;
    let held: Vec<(&'static str, usize)> = NativeChildHost::for_vm(env.atoms)
        .zip(CorePid::from_raw(np.pid))
        .map(|(host, cpid)| host.node.core().inner.owners.held_resources_for(cpid))
        .unwrap_or_default();

    let res = (|| -> Result<RawWord, BifErr> {
        let mut res_list = RawWord::nil();
        for (lbl, cnt) in held.into_iter().rev() {
            let l = env.intern_atom(lbl)?;
            let c = env.alloc_i64(i64::try_from(cnt).unwrap_or(i64::MAX));
            let tup = env.alloc_tuple(&[l, c])?;
            res_list = env.alloc_cons(tup, res_list);
        }
        let pairs = [
            (env.intern_atom("type")?, env.intern_atom(&ty)?),
            (env.intern_atom("home")?, env.intern_atom(home)?),
            (
                env.intern_atom("crate")?,
                env.alloc_bytes(krate.as_bytes())?,
            ),
            (env.intern_atom("generation")?, env.alloc_i64(1)),
            (
                env.intern_atom("vm_heap_bytes")?,
                env.alloc_i64(np.vm_heap_bytes as i64),
            ),
            (
                env.intern_atom("rust_heap_bytes")?,
                env.alloc_i64(rust_bytes as i64),
            ),
            (
                env.intern_atom("suspend_point")?,
                env.intern_atom(suspend_point_atom(np.pending))?,
            ),
            (env.intern_atom("held_resources")?, res_list),
        ];
        env.alloc_map_from_pairs(&pairs)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm_native:resource_info/0`: `#{Label => #{live => Live, leaked_destructors => Leaked}}`.
///
/// stability: experimental
fn impl_dreamvm_native_resource_info_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let entries = resource_detailed_info_all();
    let res = (|| -> Result<RawWord, BifErr> {
        let mut pairs = Vec::with_capacity(entries.len());
        for (name, live, leaked) in entries {
            let inner_pairs = [
                (
                    env.intern_atom("live")?,
                    env.alloc_i64(i64::try_from(live).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("leaked_destructors")?,
                    env.alloc_i64(i64::try_from(leaked).unwrap_or(i64::MAX)),
                ),
            ];
            pairs.push((
                env.intern_atom(name)?,
                env.alloc_map_from_pairs(&inner_pairs)?,
            ));
        }
        env.alloc_map_from_pairs(&pairs)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm_native:resource_info/1`: `#{live => Live, leaked_destructors => Leaked}` or `undefined`.
///
/// stability: experimental
fn impl_dreamvm_native_resource_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(label) = env.atom_str(arg) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((live, leaked)) = resource_detailed_info_one(&label) else {
        return env.ret_atom_str("undefined");
    };
    let res = (|| -> Result<RawWord, BifErr> {
        let pairs = [
            (
                env.intern_atom("live")?,
                env.alloc_i64(i64::try_from(live).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("leaked_destructors")?,
                env.alloc_i64(i64::try_from(leaked).unwrap_or(i64::MAX)),
            ),
        ];
        env.alloc_map_from_pairs(&pairs)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm:snapshot/1`: capture a bounded live VM snapshot encoded in the canonical
/// [`erly_crashdump::cbor::CrashDump`] CBOR schema (`{ok, CborBin}`).
///
/// Options map keys (all optional):
/// - `tier => summary | section | full`
/// - `sections => [processes | schedulers | memory | modules | flight_ring | wait_profiles | incidents | native_actors]`
/// - `max_procs => pos_integer()`
/// - `max_flight_events => pos_integer()`
/// - `max_bytes => pos_integer()`
/// - `incident_id => pos_integer()`
///
/// stability: experimental
fn impl_dreamvm_snapshot_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(opts_arg) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let is_map = env.is_map(opts_arg);
    if !is_map && !opts_arg.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }

    let mut opts = SnapshotOptions::default();
    let mut output_path: Option<String> = None;
    if is_map {
        let Some(pairs) = env.collect_map_pairs(opts_arg) else {
            return BifRet::err(BifErr::BadArg);
        };
        let mut parse_ok = true;
        for (k, v) in pairs {
            let Some(key_name) = env.atom_str(k) else {
                parse_ok = false;
                break;
            };
            match key_name.as_str() {
                "tier" => {
                    let Some(t) = env.atom_str(v).and_then(|s| SnapshotTier::parse(&s)) else {
                        parse_ok = false;
                        break;
                    };
                    opts.tier = t;
                }
                "redact" => {
                    let Some(r_str) = env.atom_str(v) else {
                        parse_ok = false;
                        break;
                    };
                    if !matches!(r_str.as_str(), "strict" | "debug") {
                        parse_ok = false;
                        break;
                    }
                }
                "path" => {
                    let Some(bytes) = env.as_aligned_bytes(v) else {
                        parse_ok = false;
                        break;
                    };
                    let Ok(s) = std::str::from_utf8(&bytes) else {
                        parse_ok = false;
                        break;
                    };
                    output_path = Some(s.to_owned());
                }
                "max_procs" => match env.as_i64(v) {
                    Some(n) if n > 0 => opts.max_procs = n as usize,
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "max_flight_events" => match env.as_i64(v) {
                    Some(n) if n > 0 => opts.max_flight_events = n as usize,
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "max_bytes" => match env.as_i64(v) {
                    Some(n) if n > 0 => opts.max_bytes = n as usize,
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "incident_id" => match env.as_i64(v) {
                    Some(n) if n > 0 => opts.incident_id = Some(n as u64),
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "sections" | "select" => {
                    let Ok(Some(list)) = env.try_fold_list(v, Vec::new(), |mut acc, item| {
                        acc.push(env.atom_str(item).ok_or(())?);
                        Ok::<_, ()>(acc)
                    }) else {
                        parse_ok = false;
                        break;
                    };
                    opts.sections.extend(list);
                }
                "slogan" => {
                    let Some(bytes) = env.as_aligned_bytes(v) else {
                        parse_ok = false;
                        break;
                    };
                    let Ok(s) = std::str::from_utf8(&bytes) else {
                        parse_ok = false;
                        break;
                    };
                    opts.slogan = s.to_owned();
                }
                _ => {
                    parse_ok = false;
                    break;
                }
            }
        }
        if !parse_ok {
            return BifRet::err(BifErr::BadArg);
        }
    }

    let Some(host) = NativeChildHost::for_vm(env.atoms) else {
        return env.ret_error_atom("notsup");
    };
    let inner = &host.node.core().inner;
    if inner.dir.is_real_time_clock()
        && let Some(origin) = inner.dir.real_time_origin()
    {
        opts.now_ns = origin.elapsed().as_nanos() as u64;
    } else {
        opts.collection_mode = "sim_deterministic".to_string();
    }
    let cs = host.node.core().current_code_server();
    match encode_live_snapshot_cbor(&inner.dir, cs.as_deref(), &inner.atoms, &opts) {
        Ok(cbor) => {
            if let Some(ref p) = output_path {
                if dreamvm_core_heap::has_active_isolate_quota() {
                    return env.ret_error_atom("eacces");
                }
                if let Some(fs_err) =
                    dreamvm_core_exec::sim_cluster_multi::check_current_sim_fs_fault(p)
                {
                    return env.ret_error_atom(fs_err);
                }
                return match std::fs::write(p, &cbor) {
                    Ok(()) => env.ret_atom_str("ok"),
                    Err(io_err) => {
                        let msg = io_err.to_string();
                        match env.alloc_bytes(msg.as_bytes()) {
                            Ok(bin) => env.ret_error_tuple(bin),
                            Err(e) => BifRet::err(e),
                        }
                    }
                };
            }
            match env.alloc_bytes(&cbor) {
                Ok(bin) => env.ret_ok_tuple(bin),
                Err(e) => BifRet::err(e),
            }
        }
        Err(msg) => match env.alloc_bytes(msg.as_bytes()) {
            Ok(bin) => env.ret_error_tuple(bin),
            Err(e) => BifRet::err(e),
        },
    }
}

fn build_incident_map(
    env: &mut CoreBifEnv<'_, '_, '_>,
    rec: &dreamvm_core_actor::IncidentRecord,
) -> Result<RawWord, BifErr> {
    let mut senders = RawWord::nil();
    for spid in rec.recent_senders.iter().rev() {
        let s = format_pid_for_dump(*spid);
        let sb = env.alloc_bytes(s.as_bytes())?;
        senders = env.alloc_cons(sb, senders);
    }
    let mut events = RawWord::nil();
    for ev in rec.actor_events.iter().rev() {
        let ev_pairs = [
            (env.intern_atom("seq")?, env.alloc_i64(ev.seq as i64)),
            (
                env.intern_atom("sched_id")?,
                env.alloc_i64(i64::from(ev.sched_id)),
            ),
            (env.intern_atom("kind")?, env.intern_atom(ev.kind.as_str())?),
            (
                env.intern_atom("deschedule_reason")?,
                env.intern_atom(ev.deschedule_reason().as_str())?,
            ),
            (
                env.intern_atom("actor_pid")?,
                env.alloc_bytes(format_pid_for_dump(ev.actor_pid).as_bytes())?,
            ),
            (
                env.intern_atom("reductions")?,
                env.alloc_i64(i64::from(ev.reductions)),
            ),
        ];
        let emap = env.alloc_map_from_pairs(&ev_pairs)?;
        events = env.alloc_cons(emap, events);
    }
    let wp_pairs = [
        (
            env.intern_atom("executing_ns")?,
            env.alloc_i64(rec.wait_profile.executing_ns as i64),
        ),
        (
            env.intern_atom("run_queue_wait_ns")?,
            env.alloc_i64(rec.wait_profile.run_queue_wait_ns as i64),
        ),
        (
            env.intern_atom("receive_wait_ns")?,
            env.alloc_i64(rec.wait_profile.receive_wait_ns as i64),
        ),
        (
            env.intern_atom("trap_offload_wait_ns")?,
            env.alloc_i64(rec.wait_profile.trap_offload_wait_ns as i64),
        ),
    ];
    let wp_map = env.alloc_map_from_pairs(&wp_pairs)?;
    let pairs = [
        (
            env.intern_atom("incident_id")?,
            env.alloc_i64(rec.id.0 as i64),
        ),
        (
            env.intern_atom("timestamp_ns")?,
            env.alloc_i64(rec.timestamp_ns as i64),
        ),
        (
            env.intern_atom("crashed_pid")?,
            env.alloc_bytes(format_pid_for_dump(rec.crashed_pid).as_bytes())?,
        ),
        (
            env.intern_atom("sched_id")?,
            env.alloc_i64(i64::from(rec.sched_id)),
        ),
        (
            env.intern_atom("exit_reason")?,
            env.alloc_bytes(rec.exit_reason.as_bytes())?,
        ),
        (env.intern_atom("recent_senders")?, senders),
        (env.intern_atom("events")?, events),
        (env.intern_atom("wait_profile")?, wp_map),
    ];
    env.alloc_map_from_pairs(&pairs)
}

/// `dreamvm:incident_info/1`: look up a crash-frozen [`IncidentId`] (`pos_integer()`) or `latest`.
///
/// stability: experimental
fn impl_dreamvm_incident_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(host) = NativeChildHost::for_vm(env.atoms) else {
        return env.ret_atom_str("undefined");
    };
    let incidents = &host.node.core().inner.dir.incidents;
    let rec = if env.is_atom_str(arg, "latest") {
        incidents.recent().pop()
    } else if env.is_atom_str(arg, "all") {
        let all = incidents.recent();
        let res = (|| -> Result<RawWord, BifErr> {
            let mut items = Vec::with_capacity(all.len());
            for r in &all {
                items.push(build_incident_map(env, r)?);
            }
            env.alloc_proper_list(&items)
        })();
        return match res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    } else if let Some(id) = env.as_i64(arg)
        && id > 0
    {
        incidents.get(IncidentId(id as u64))
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    match rec {
        Some(r) => match build_incident_map(env, &r) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        },
        None => env.ret_atom_str("undefined"),
    }
}

macro_rules! register_bif {
    ($entry:ident, $implementation:path, $module:literal, $function:literal, $arity:literal) => {
        fn $entry<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            $implementation(env, args)
        }

        inventory::submit! {
            CoreBifRegistration {
                module: $module,
                function: $function,
                arity: $arity,
                base_cost: 5,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $entry,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($entry)),
            }
        }
    };
}

register_bif!(
    cbif_dreamvm_snapshot_1,
    impl_dreamvm_snapshot_1,
    "dreamvm",
    "snapshot",
    1
);
register_bif!(
    cbif_dreamvm_incident_info_1,
    impl_dreamvm_incident_info_1,
    "dreamvm",
    "incident_info",
    1
);
register_bif!(
    cbif_dreamvm_native_info_0,
    impl_dreamvm_native_info_0,
    "dreamvm_native",
    "info",
    0
);
register_bif!(
    cbif_dreamvm_native_info_1,
    impl_dreamvm_native_info_1,
    "dreamvm_native",
    "info",
    1
);
register_bif!(
    cbif_dreamvm_native_resource_info_0,
    impl_dreamvm_native_resource_info_0,
    "dreamvm_native",
    "resource_info",
    0
);
register_bif!(
    cbif_dreamvm_native_resource_info_1,
    impl_dreamvm_native_resource_info_1,
    "dreamvm_native",
    "resource_info",
    1
);

pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([
        cbif_dreamvm_snapshot_1 as *const (),
        cbif_dreamvm_incident_info_1 as *const (),
        cbif_dreamvm_native_info_0 as *const (),
        cbif_dreamvm_native_info_1 as *const (),
        cbif_dreamvm_native_resource_info_0 as *const (),
        cbif_dreamvm_native_resource_info_1 as *const (),
    ])
    .len()
}
