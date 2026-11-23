//! Observability & native introspection BIFs:
//! - `dreamvm:snapshot/1`: live bounded CBOR VM snapshot sharing the [`dreamvm_logging::CrashDump`] schema.
//! - `dreamvm:incident_info/1`: retrieve a crash-frozen [`dreamvm_core_actor::IncidentRecord`] by `IncidentId`.
//! - `dreamvm_native:info/0,1`: rich native process introspection (`OriginAlloc` `rust_heap_bytes`,
//!   `vm_heap_bytes`, `suspend_point`, `held_resources`, and grouped cohort summaries).
//! - `dreamvm_native:resource_info/0,1`: live counts and `leaked_destructors` per resource label.

use std::collections::BTreeMap;

use dreamvm_core_actor::{IncidentId, NativeKind, NativePending, NativeProcess};
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatExceptionSpec, CompatNativeBuild,
    CompatNativeCall, CompatOutcome, CompatV1BifKind, dispatch_v1_as_core_bif,
};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifRet, BifVal};
use dreamvm_core_exec::snapshot_cbor::{
    SnapshotOptions, encode_live_snapshot_cbor, format_pid_for_dump,
};
use dreamvm_logging::crashdump::SnapshotTier;
use dreamvm_resources::core_resource::CorePid;
use dreamvm_resources::{resource_detailed_info_all, resource_detailed_info_one};

use crate::native_children::NativeChildHost;

fn crate_banner(kind: NativeKind) -> String {
    let pkg = match kind {
        NativeKind::RustFiber => "dreamvm-fiber",
        _ => "dreamvm-host-runtime",
    };
    format!("{pkg}@{}", env!("CARGO_PKG_VERSION"))
}

fn home_atom(call: &CompatNativeCall<'_>, np: &NativeProcess) -> &'static str {
    if matches!(np.kind, NativeKind::RustFuture) {
        let is_with_proc = call
            .with_atoms(NativeChildHost::for_vm)
            .and_then(|host| host.node.core().inner.dir.slot_for_pid(np.pid))
            .and_then(|s| s.initial_call())
            .and_then(|(_, f, _)| call.with_atoms(|atoms| atoms.resolve(f)))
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

fn type_label(call: &CompatNativeCall<'_>, np: &NativeProcess) -> String {
    match np.type_name {
        Some(atom) => call
            .with_atoms(|atoms| atoms.resolve(atom))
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
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let procs: Vec<NativeProcess> = call
        .with_atoms(NativeChildHost::for_vm)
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
        let ty = type_label(call, np);
        let home = home_atom(call, np);
        let agg = groups.entry((krate, ty, home)).or_default();
        agg.count += 1;
        agg.queue_depth += u64::from(np.queue_depth);
        agg.vm_heap_bytes += np.vm_heap_bytes;
        if np.origin_slot != 0 && !agg.seen_slots.contains(&np.origin_slot) {
            agg.seen_slots.push(np.origin_slot);
            agg.rust_heap_bytes += dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64;
        }
    }

    call.return_built(|b| {
        let mut items = Vec::with_capacity(groups.len());
        for ((krate, ty, home), agg) in groups {
            let pairs = [
                (b.atom_str("crate")?, b.bytes(krate.as_bytes())?),
                (b.atom_str("type")?, b.atom_str(&ty)?),
                (b.atom_str("home")?, b.atom_str(home)?),
                (b.atom_str("count")?, b.i64(agg.count as i64)?),
                (b.atom_str("queue_depth")?, b.i64(agg.queue_depth as i64)?),
                (
                    b.atom_str("vm_heap_bytes")?,
                    b.i64(agg.vm_heap_bytes as i64)?,
                ),
                (
                    b.atom_str("rust_heap_bytes")?,
                    b.i64(agg.rust_heap_bytes as i64)?,
                ),
            ];
            items.push(b.map_from_pairs(&pairs)?);
        }
        b.proper_list(&items)
    })
}

/// `dreamvm_native:info/1`: detailed per-process native introspection map (`rust_heap_bytes`,
/// `vm_heap_bytes`, `suspend_point`, `held_resources`, `generation`).
///
/// stability: experimental
fn impl_dreamvm_native_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(arg) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if !arg.is_pid() {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let procs: Vec<NativeProcess> = call
        .with_atoms(NativeChildHost::for_vm)
        .map(|host| host.node.core().inner.dir.native_processes())
        .unwrap_or_default();
    let Some(np) = procs.into_iter().find(|p| p.pid == arg.raw()) else {
        return call.return_atom_str("undefined");
    };
    let ty = type_label(call, &np);
    let home = home_atom(call, &np);
    let krate = crate_banner(np.kind);
    let rust_bytes = dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64;
    let held: Vec<(&'static str, usize)> = call
        .with_atoms(NativeChildHost::for_vm)
        .zip(CorePid::from_raw(np.pid))
        .map(|(host, cpid)| host.node.core().inner.owners.held_resources_for(cpid))
        .unwrap_or_default();

    call.return_built(|b| {
        let mut res_list = b.nil()?;
        for (lbl, cnt) in held.into_iter().rev() {
            let l = b.atom_str(lbl)?;
            let c = b.i64(i64::try_from(cnt).unwrap_or(i64::MAX))?;
            let tup = b.tuple(&[l, c])?;
            res_list = b.cons(tup, res_list)?;
        }
        let pairs = [
            (b.atom_str("type")?, b.atom_str(&ty)?),
            (b.atom_str("home")?, b.atom_str(home)?),
            (b.atom_str("crate")?, b.bytes(krate.as_bytes())?),
            (b.atom_str("generation")?, b.i64(1)?),
            (
                b.atom_str("vm_heap_bytes")?,
                b.i64(np.vm_heap_bytes as i64)?,
            ),
            (b.atom_str("rust_heap_bytes")?, b.i64(rust_bytes as i64)?),
            (
                b.atom_str("suspend_point")?,
                b.atom_str(suspend_point_atom(np.pending))?,
            ),
            (b.atom_str("held_resources")?, res_list),
        ];
        b.map_from_pairs(&pairs)
    })
}

/// `dreamvm_native:resource_info/0`: `#{Label => #{live => Live, leaked_destructors => Leaked}}`.
///
/// stability: experimental
fn impl_dreamvm_native_resource_info_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let entries = resource_detailed_info_all();
    call.return_built(|b| {
        let mut pairs = Vec::with_capacity(entries.len());
        for (name, live, leaked) in entries {
            let inner_pairs = [
                (
                    b.atom_str("live")?,
                    b.i64(i64::try_from(live).unwrap_or(i64::MAX))?,
                ),
                (
                    b.atom_str("leaked_destructors")?,
                    b.i64(i64::try_from(leaked).unwrap_or(i64::MAX))?,
                ),
            ];
            pairs.push((b.atom_str(name)?, b.map_from_pairs(&inner_pairs)?));
        }
        b.map_from_pairs(&pairs)
    })
}

/// `dreamvm_native:resource_info/1`: `#{live => Live, leaked_destructors => Leaked}` or `undefined`.
///
/// stability: experimental
fn impl_dreamvm_native_resource_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(arg) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(label) = arg.as_atom_str() else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some((live, leaked)) = resource_detailed_info_one(&label) else {
        return call.return_atom_str("undefined");
    };
    call.return_built(|b| {
        let pairs = [
            (
                b.atom_str("live")?,
                b.i64(i64::try_from(live).unwrap_or(i64::MAX))?,
            ),
            (
                b.atom_str("leaked_destructors")?,
                b.i64(i64::try_from(leaked).unwrap_or(i64::MAX))?,
            ),
        ];
        b.map_from_pairs(&pairs)
    })
}

/// `dreamvm:snapshot/1`: capture a bounded live VM snapshot encoded in the canonical
/// [`dreamvm_logging::CrashDump`] CBOR schema (`{ok, CborBin}`).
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
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(opts_arg) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if !opts_arg.is_map() && !opts_arg.raw().is_nil() {
        return call.raise(CompatExceptionSpec::Badarg);
    }

    let mut opts = SnapshotOptions::default();
    let mut output_path: Option<String> = None;
    if opts_arg.is_map() {
        let parse_res = opts_arg.try_for_each_map_entry(|k, v| -> Result<bool, ()> {
            let key_name = k.as_atom_str().ok_or(())?;
            match key_name.as_str() {
                "tier" => {
                    let t_str = v.as_atom_str().ok_or(())?;
                    opts.tier = SnapshotTier::parse(&t_str).ok_or(())?;
                }
                "redact" => {
                    let r_str = v.as_atom_str().ok_or(())?;
                    if !matches!(r_str.as_str(), "strict" | "debug") {
                        return Err(());
                    }
                }
                "path" => {
                    let bytes = v.as_aligned_bytes().ok_or(())?;
                    let s = std::str::from_utf8(&bytes).map_err(|_| ())?;
                    output_path = Some(s.to_owned());
                }
                "max_procs" => match v.as_i64() {
                    Some(n) if n > 0 => opts.max_procs = n as usize,
                    _ => return Err(()),
                },
                "max_flight_events" => match v.as_i64() {
                    Some(n) if n > 0 => opts.max_flight_events = n as usize,
                    _ => return Err(()),
                },
                "max_bytes" => match v.as_i64() {
                    Some(n) if n > 0 => opts.max_bytes = n as usize,
                    _ => return Err(()),
                },
                "incident_id" => match v.as_i64() {
                    Some(n) if n > 0 => opts.incident_id = Some(n as u64),
                    _ => return Err(()),
                },
                "sections" | "select" => {
                    let list = v
                        .try_fold_list(Vec::new(), |mut acc, item| {
                            acc.push(item.as_atom_str().ok_or(())?);
                            Ok(acc)
                        })?
                        .ok_or(())?;
                    opts.sections.extend(list);
                }
                "slogan" => {
                    let bytes = v.as_aligned_bytes().ok_or(())?;
                    let s = std::str::from_utf8(&bytes).map_err(|_| ())?;
                    opts.slogan = s.to_owned();
                }
                _ => return Err(()),
            }
            Ok(true)
        });
        if !matches!(parse_res, Ok(Some(_))) {
            return call.raise(CompatExceptionSpec::Badarg);
        }
    }

    let Some(host) = call.with_atoms(NativeChildHost::for_vm) else {
        return call.return_built(|b| {
            let err = b.atom_str("error")?;
            let notsup = b.atom_str("notsup")?;
            b.tuple(&[err, notsup])
        });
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
                    return call.return_built(|b| {
                        let err = b.atom_str("error")?;
                        let reason = b.atom_str("eacces")?;
                        b.tuple(&[err, reason])
                    });
                }
                if let Some(fs_err) =
                    dreamvm_core_exec::sim_cluster_multi::check_current_sim_fs_fault(p)
                {
                    return call.return_built(|b| {
                        let err = b.atom_str("error")?;
                        let reason = b.atom_str(fs_err)?;
                        b.tuple(&[err, reason])
                    });
                }
                return match std::fs::write(p, &cbor) {
                    Ok(()) => call.return_atom_str("ok"),
                    Err(io_err) => call.return_built(|b| {
                        let err = b.atom_str("error")?;
                        let msg = io_err.to_string();
                        let bin = b.bytes(msg.as_bytes())?;
                        b.tuple(&[err, bin])
                    }),
                };
            }
            call.return_built(|b| {
                let ok = b.atom_str("ok")?;
                let bin = b.bytes(&cbor)?;
                b.tuple(&[ok, bin])
            })
        }
        Err(msg) => call.return_built(|b| {
            let err = b.atom_str("error")?;
            let bin = b.bytes(msg.as_bytes())?;
            b.tuple(&[err, bin])
        }),
    }
}

fn build_incident_map<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    rec: &dreamvm_core_actor::IncidentRecord,
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let mut senders = b.nil()?;
    for spid in rec.recent_senders.iter().rev() {
        let s = format_pid_for_dump(*spid);
        let sb = b.bytes(s.as_bytes())?;
        senders = b.cons(sb, senders)?;
    }
    let mut events = b.nil()?;
    for ev in rec.actor_events.iter().rev() {
        let ev_pairs = [
            (b.atom_str("seq")?, b.i64(ev.seq as i64)?),
            (b.atom_str("sched_id")?, b.i64(i64::from(ev.sched_id))?),
            (b.atom_str("kind")?, b.atom_str(ev.kind.as_str())?),
            (
                b.atom_str("deschedule_reason")?,
                b.atom_str(ev.deschedule_reason().as_str())?,
            ),
            (
                b.atom_str("actor_pid")?,
                b.bytes(format_pid_for_dump(ev.actor_pid).as_bytes())?,
            ),
            (b.atom_str("reductions")?, b.i64(i64::from(ev.reductions))?),
        ];
        let emap = b.map_from_pairs(&ev_pairs)?;
        events = b.cons(emap, events)?;
    }
    let wp_pairs = [
        (
            b.atom_str("executing_ns")?,
            b.i64(rec.wait_profile.executing_ns as i64)?,
        ),
        (
            b.atom_str("run_queue_wait_ns")?,
            b.i64(rec.wait_profile.run_queue_wait_ns as i64)?,
        ),
        (
            b.atom_str("receive_wait_ns")?,
            b.i64(rec.wait_profile.receive_wait_ns as i64)?,
        ),
        (
            b.atom_str("trap_offload_wait_ns")?,
            b.i64(rec.wait_profile.trap_offload_wait_ns as i64)?,
        ),
    ];
    let wp_map = b.map_from_pairs(&wp_pairs)?;
    let pairs = [
        (b.atom_str("incident_id")?, b.i64(rec.id.0 as i64)?),
        (b.atom_str("timestamp_ns")?, b.i64(rec.timestamp_ns as i64)?),
        (
            b.atom_str("crashed_pid")?,
            b.bytes(format_pid_for_dump(rec.crashed_pid).as_bytes())?,
        ),
        (b.atom_str("sched_id")?, b.i64(i64::from(rec.sched_id))?),
        (
            b.atom_str("exit_reason")?,
            b.bytes(rec.exit_reason.as_bytes())?,
        ),
        (b.atom_str("recent_senders")?, senders),
        (b.atom_str("events")?, events),
        (b.atom_str("wait_profile")?, wp_map),
    ];
    b.map_from_pairs(&pairs)
}

/// `dreamvm:incident_info/1`: look up a crash-frozen [`IncidentId`] (`pos_integer()`) or `latest`.
///
/// stability: experimental
fn impl_dreamvm_incident_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(arg) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(host) = call.with_atoms(NativeChildHost::for_vm) else {
        return call.return_atom_str("undefined");
    };
    let incidents = &host.node.core().inner.dir.incidents;
    let rec = if arg.is_atom_str("latest") {
        incidents.recent().pop()
    } else if arg.is_atom_str("all") {
        let all = incidents.recent();
        return call.return_built(|b| {
            let mut items = Vec::with_capacity(all.len());
            for r in &all {
                items.push(build_incident_map(b, r)?);
            }
            b.proper_list(&items)
        });
    } else if let Some(id) = arg.as_i64()
        && id > 0
    {
        incidents.get(IncidentId(id as u64))
    } else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match rec {
        Some(r) => call.return_built(|b| build_incident_map(b, &r)),
        None => call.return_atom_str("undefined"),
    }
}

macro_rules! register_bif {
    ($entry:ident, $implementation:path, $module:literal, $function:literal, $arity:literal) => {
        fn $entry<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            dispatch_v1_as_core_bif(env, args, CompatV1BifKind::Stateless($implementation), None)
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
