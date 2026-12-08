#![forbid(unsafe_code)]

//! Observability & native introspection BIFs:
//! - `dreamvm:snapshot/1`: live bounded CBOR VM snapshot sharing the `erly_crashdump::cbor::CrashDump` schema.
//! - `dreamvm_native:info/0,1`: rich native process introspection (`OriginAlloc` `rust_heap_bytes`,
//!   `vm_heap_bytes`, `suspend_point`, `held_resources`, and grouped cohort summaries).
//! - `dreamvm_native:resource_info/0,1`: live counts and `leaked_destructors` per resource label.

use std::collections::BTreeMap;

use dreamvm_core_actor::{NativeKind, NativePending, NativeProcess};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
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
        let is_with_proc = NativeChildHost::for_vm(env.meta.atoms)
            .and_then(|host| host.node.core().inner.dir.slot_for_pid(np.pid))
            .and_then(|s| s.initial_call())
            .and_then(|(_, f, _)| env.meta.atoms.resolve(f))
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
            .meta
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
    let procs: Vec<NativeProcess> = NativeChildHost::for_vm(env.meta.atoms)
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
                (env.intern_atom("count")?, env.alloc_u64(agg.count)),
                (
                    env.intern_atom("queue_depth")?,
                    env.alloc_u64(agg.queue_depth),
                ),
                (
                    env.intern_atom("vm_heap_bytes")?,
                    env.alloc_u64(agg.vm_heap_bytes),
                ),
                (
                    env.intern_atom("rust_heap_bytes")?,
                    env.alloc_u64(agg.rust_heap_bytes),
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
    let Some(arg) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !env.is_pid(arg) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(np) = NativeChildHost::for_vm(env.meta.atoms)
        .and_then(|host| host.node.core().inner.dir.native_process(arg))
    else {
        return env.ret_atom_str("undefined");
    };
    let ty = type_label(env, &np);
    let home = home_atom(env, &np);
    let krate = crate_banner(np.kind);
    let rust_bytes = dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64;
    let held: Vec<(&'static str, usize)> = NativeChildHost::for_vm(env.meta.atoms)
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
                env.alloc_u64(np.vm_heap_bytes),
            ),
            (
                env.intern_atom("rust_heap_bytes")?,
                env.alloc_u64(rust_bytes),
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
    let Some(arg) = args.first().map(|v| v.raw(BIF_RAW)) else {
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
/// Options map keys (all optional; any other key is `badarg`):
/// - `tier => summary | section | full`
/// - `sections => [processes | schedulers | memory | modules | flight_ring | wait_profiles | incidents | shadow_stacks | native_actors]`
/// - `max_procs => pos_integer()`
/// - `max_flight_events => pos_integer()`
/// - `max_bytes => pos_integer()`: an oversized `section` or `full` snapshot falls back to
///   `summary`; `{error, Message}` when even the summary does not fit
/// - `incident_id => pos_integer()`
/// - `slogan => binary()`: the dump's slogan line
/// - `path => binary()`: write the snapshot to this file and return `ok` instead of
///   `{ok, CborBin}`
///
/// stability: experimental
fn impl_dreamvm_snapshot_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(opts_arg) = args.first().map(|v| v.raw(BIF_RAW)) else {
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
                    Some(n) if n > 0 => opts.max_procs = saturate(n, usize::MAX),
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "max_flight_events" => match env.as_i64(v) {
                    Some(n) if n > 0 => opts.max_flight_events = saturate(n, usize::MAX),
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "max_bytes" => match env.as_i64(v) {
                    Some(n) if n > 0 => opts.max_bytes = saturate(n, usize::MAX),
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "incident_id" => match env.as_u64(v) {
                    Some(n) if n > 0 => opts.incident_id = Some(n),
                    _ => {
                        parse_ok = false;
                        break;
                    }
                },
                "sections" => {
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

    let Some(host) = NativeChildHost::for_vm(env.meta.atoms) else {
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
                return match write_snapshot_file(std::path::Path::new(p), &cbor) {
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

/// `value` as `T`, or `max` when it is beyond `T`'s range: a limit larger than
/// the target's native width is no limit at all.
fn saturate<T: TryFrom<i64>>(value: i64, max: T) -> T {
    T::try_from(value).unwrap_or(max)
}

/// Publishes `bytes` at `path` so that a failed write leaves an earlier
/// snapshot there untouched: the bytes go to a staging file beside the
/// destination and replace it by rename. A symlinked destination is written
/// through, even when its referent does not exist yet, and an existing file's
/// permissions carry over. The staging file is private until the bytes are
/// complete.
fn write_snapshot_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
    let destination = resolve_destination(path)?;
    let name = destination
        .file_name()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let staged = destination.with_file_name(format!(
        ".{}.{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    publish_staged(&staged, &destination, bytes)
}

/// Creates `staged` (which must not exist) for a snapshot that will replace
/// Create the staging file owner-only (`0o600` on Unix) so no byte is ever
/// readable by another user or group before publication applies any preserved
/// destination mode.
fn create_staging(
    staged: &std::path::Path,
    existing: Option<&std::fs::Metadata>,
) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let _ = existing;
    options.open(staged)
}

fn publish_staged(
    staged: &std::path::Path,
    destination: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::Write as _;

    let existing = std::fs::metadata(destination).ok();
    // The staging path is ours only once `create_new` succeeds: an occupied
    // path belongs to someone else and must survive the failure.
    let mut file = create_staging(staged, existing.as_ref())?;
    let written = (|| {
        file.write_all(bytes)?;
        if let Some(existing) = &existing {
            file.set_permissions(existing.permissions())?;
        }
        file.sync_all()
    })();
    drop(file);
    let published = written.and_then(|()| std::fs::rename(staged, destination));
    published.inspect_err(|_| {
        let _ = std::fs::remove_file(staged);
    })
}

fn has_trailing_separator(path: &std::path::Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    #[cfg(windows)]
    {
        bytes.ends_with(b"/") || bytes.ends_with(b"\\")
    }
    #[cfg(not(windows))]
    {
        bytes.ends_with(b"/")
    }
}

/// The file `path` names after following any symlink chain, including links
/// whose referent does not exist yet (the write creates it). Relative link
/// targets resolve against the link's directory.
fn resolve_destination(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    const MAX_LINK_HOPS: usize = 40;
    let mut current = path.to_path_buf();
    for _ in 0..MAX_LINK_HOPS {
        if has_trailing_separator(&current) {
            return Err(std::io::Error::from(std::io::ErrorKind::IsADirectory));
        }
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&current)?;
                current = current
                    .parent()
                    .unwrap_or(std::path::Path::new(""))
                    .join(target);
            }
            Ok(_) => return resolved_in_parent(&current),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return resolved_in_parent(&current);
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("too many levels of symbolic links"))
}

/// `file` with its directory canonicalized (the file itself is not a link).
fn resolved_in_parent(file: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let name = file
        .file_name()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let parent = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    Ok(std::fs::canonicalize(parent)?.join(name))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopSort {
    Executing,
    Memory,
    Mailbox,
}

#[derive(Clone, Copy, Debug)]
struct TopOptions {
    limit: usize,
    sort: TopSort,
    native_only: bool,
    grains: bool,
}

impl Default for TopOptions {
    fn default() -> Self {
        Self {
            limit: 25,
            sort: TopSort::Executing,
            native_only: false,
            grains: false,
        }
    }
}

fn parse_top_options(env: &mut CoreBifEnv<'_, '_, '_>, arg: RawWord) -> Result<TopOptions, BifErr> {
    let mut opts = TopOptions::default();
    if arg.is_nil() {
        return Ok(opts);
    }
    let pairs: Vec<(RawWord, RawWord)> = if env.is_map(arg) {
        env.collect_map_pairs(arg).ok_or(BifErr::BadArg)?
    } else {
        let Some(Some(list)) = env
            .try_fold_list(arg, Vec::new(), |mut acc, item| {
                if let Some(&[k, v]) = env.tuple_elements(item) {
                    acc.push((k, v));
                    Ok::<_, ()>(acc)
                } else {
                    Err(())
                }
            })
            .ok()
        else {
            return Err(BifErr::BadArg);
        };
        list
    };

    for (k, v) in pairs {
        let Some(key) = env.atom_str(k) else {
            return Err(BifErr::BadArg);
        };
        match key.as_str() {
            "limit" => match env.as_i64(v) {
                Some(n) if n > 0 => opts.limit = usize::try_from(n).unwrap_or(usize::MAX).min(4096),
                _ => return Err(BifErr::BadArg),
            },
            "sort" => match env.atom_str(v).as_deref() {
                Some("executing") => opts.sort = TopSort::Executing,
                Some("memory") => opts.sort = TopSort::Memory,
                Some("mailbox") => opts.sort = TopSort::Mailbox,
                _ => return Err(BifErr::BadArg),
            },
            "native_only" => match env.atom_str(v).as_deref() {
                Some("true") => opts.native_only = true,
                Some("false") => opts.native_only = false,
                _ => return Err(BifErr::BadArg),
            },
            "grains" => match env.atom_str(v).as_deref() {
                Some("true") => opts.grains = true,
                Some("false") => opts.grains = false,
                _ => return Err(BifErr::BadArg),
            },
            _ => return Err(BifErr::BadArg),
        }
    }
    Ok(opts)
}

/// `dreamvm:top/0`: live actor, scheduler, memory, and `OriginAlloc` stripe summary.
///
/// stability: experimental
fn impl_dreamvm_top_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    run_dreamvm_top(env, TopOptions::default())
}

/// `dreamvm:top/1`: live actor, scheduler, memory, `OriginAlloc` stripe, and optional grain summary.
///
/// stability: experimental
fn impl_dreamvm_top_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let opts = match parse_top_options(env, arg) {
        Ok(o) => o,
        Err(e) => return BifRet::err(e),
    };
    run_dreamvm_top(env, opts)
}

/// `dreamvm:top/0,1`: live actor, scheduler, memory, and `OriginAlloc` stripe summary.
fn run_dreamvm_top<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, opts: TopOptions) -> BifRet<'call> {
    use std::sync::atomic::Ordering;

    let Some(host) = NativeChildHost::for_vm(env.meta.atoms) else {
        return env.ret_error_atom("notsup");
    };
    let inner = &host.node.core().inner;
    let dir = &inner.dir;
    let cs = host.node.core().current_code_server();

    let native_list = dir.native_processes();
    let mut native_by_pid: BTreeMap<u64, NativeProcess> = BTreeMap::new();
    let mut origin_totals: BTreeMap<u16, u64> = BTreeMap::new();
    for np in &native_list {
        native_by_pid.insert(np.pid.0, *np);
        if np.origin_slot != 0 {
            origin_totals
                .entry(np.origin_slot)
                .or_insert_with(|| dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64);
        }
    }
    let total_rust_bytes: u64 = origin_totals.values().copied().sum();

    /// One eligible actor. Sorting only needs the numeric fields; the display
    /// labels are filled in for the rows that survive the limit.
    struct ProcRow {
        pid: RawWord,
        native: Option<NativeProcess>,
        pid_str: String,
        reg_name: Option<String>,
        status: &'static str,
        executing_us: u64,
        vm_heap_bytes: u64,
        rust_heap_bytes: u64,
        memory_bytes: u64,
        mailbox_len: u64,
        mfa: Option<(u32, u32, i64)>,
        is_native: bool,
        home: Option<&'static str>,
        native_type: Option<String>,
    }

    let all_pids = dir.all_live_pids();
    let mut total_processes: u64 = 0;
    let mut total_native_processes: u64 = 0;
    let mut total_vm_heap_bytes: u64 = 0;
    let mut rows: Vec<ProcRow> = Vec::with_capacity(all_pids.len());

    for pid in all_pids {
        let Some(slot) = dir.slot_for_pid(pid) else {
            continue;
        };
        total_processes += 1;
        let vm_heap_bytes = slot
            .total_heap_words
            .load(Ordering::Acquire)
            .saturating_mul(8);
        total_vm_heap_bytes = total_vm_heap_bytes.saturating_add(vm_heap_bytes);

        let np_opt = native_by_pid.get(&pid.0).copied();
        let origin_slot = np_opt.map_or_else(|| slot.native_origin_slot(), |np| np.origin_slot);
        let is_native = np_opt.is_some() || origin_slot != 0;
        if is_native {
            total_native_processes += 1;
        }
        if opts.native_only && !is_native {
            continue;
        }
        let rust_heap_bytes = if origin_slot != 0 {
            origin_totals
                .get(&origin_slot)
                .copied()
                .unwrap_or_else(|| dreamvm_alloc::origin_live_bytes(origin_slot) as u64)
        } else {
            0
        };
        let memory_bytes = vm_heap_bytes.saturating_add(rust_heap_bytes);
        let mailbox_len = u64::from(
            slot.msg_queue_len
                .load(Ordering::Acquire)
                .saturating_add(slot.pending_signal_len()),
        );
        // A process's reductions live on its scheduler; the published wait
        // profile gives the time it has spent executing.
        let executing_us = slot.wait_profile_snapshot(0).executing_ns / 1_000;
        let bits = slot.proc_flags_bits.load(Ordering::Acquire);
        let status = if (bits & dreamvm_core_actor::PROC_FLAG_SUSPENDED) != 0 {
            "suspended"
        } else if (bits & dreamvm_core_actor::PROC_FLAG_WAITING) != 0 {
            "waiting"
        } else {
            "runnable"
        };
        let packed_mfa = slot.cur_mfa_packed.load(Ordering::Acquire);
        let mfa = if packed_mfa == 0 {
            None
        } else {
            let ar = if (packed_mfa & (1u64 << 62)) != 0 {
                -1
            } else {
                ((packed_mfa >> 48) & 0xFF) as i64
            };
            let m = ((packed_mfa >> 24) & 0xFF_FFFF) as u32;
            let f = (packed_mfa & 0xFF_FFFF) as u32;
            Some((m, f, ar))
        };
        rows.push(ProcRow {
            pid,
            native: np_opt,
            pid_str: String::new(),
            reg_name: None,
            status,
            executing_us,
            vm_heap_bytes,
            rust_heap_bytes,
            memory_bytes,
            mailbox_len,
            mfa,
            is_native,
            home: None,
            native_type: None,
        });
    }

    let by_sort = |a: &ProcRow, b: &ProcRow| match opts.sort {
        TopSort::Executing => b
            .executing_us
            .cmp(&a.executing_us)
            .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            .then_with(|| a.pid.0.cmp(&b.pid.0)),
        TopSort::Memory => b
            .memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| b.executing_us.cmp(&a.executing_us))
            .then_with(|| a.pid.0.cmp(&b.pid.0)),
        TopSort::Mailbox => b
            .mailbox_len
            .cmp(&a.mailbox_len)
            .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            .then_with(|| a.pid.0.cmp(&b.pid.0)),
    };
    if opts.limit < rows.len() {
        rows.select_nth_unstable_by(opts.limit, by_sort);
        rows.truncate(opts.limit);
    }
    rows.sort_by(by_sort);
    for row in &mut rows {
        row.pid_str = format_pid_for_dump(row.pid);
        row.reg_name = dir
            .registered_name_of(row.pid)
            .and_then(|a| inner.atoms.resolve(a));
        row.home = row.native.map(|np| home_atom(env, &np));
        row.native_type = row.native.map(|np| type_label(env, &np));
    }

    let mut total_code_bytes: u64 = 0;
    if let Some(ref server) = cs {
        for mod_atom in server.modules_with_code() {
            if let Some(m) = server.get_active(mod_atom) {
                total_code_bytes =
                    total_code_bytes.saturating_add(m.insns.len().saturating_mul(8) as u64);
            }
            if let Some(m) = server.get_old(mod_atom) {
                total_code_bytes =
                    total_code_bytes.saturating_add(m.insns.len().saturating_mul(8) as u64);
            }
        }
    }

    let online = dir.online_schedulers();
    let sched_stats: Vec<(u32, u64, u64, u64)> = dir
        .shards
        .iter()
        .take(online)
        .enumerate()
        .map(|(idx, shard)| {
            (
                (idx + 1) as u32,
                shard.stats.run_queue_length(),
                shard.stats.reductions(),
                shard.stats.turns(),
            )
        })
        .collect();
    let total_reds: u64 = sched_stats.iter().map(|s| s.2).sum();
    let total_run_queue: u64 = sched_stats.iter().map(|s| s.1).sum();

    let res = (|| -> Result<RawWord, BifErr> {
        let mut sched_items = Vec::with_capacity(sched_stats.len());
        for (id, qlen, reds, turns) in sched_stats {
            let pairs = [
                (env.intern_atom("id")?, env.alloc_i64(i64::from(id))),
                (
                    env.intern_atom("run_queue_len")?,
                    env.alloc_i64(i64::try_from(qlen).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("reductions")?,
                    env.alloc_i64(i64::try_from(reds).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("turns")?,
                    env.alloc_i64(i64::try_from(turns).unwrap_or(i64::MAX)),
                ),
            ];
            sched_items.push(env.alloc_map_from_pairs(&pairs)?);
        }
        let scheds_list = env.alloc_proper_list(&sched_items)?;

        let mut stripe_items = Vec::with_capacity(origin_totals.len());
        for (slot_id, bytes) in origin_totals {
            let spairs = [
                (env.intern_atom("slot")?, env.alloc_i64(i64::from(slot_id))),
                (
                    env.intern_atom("bytes")?,
                    env.alloc_i64(i64::try_from(bytes).unwrap_or(i64::MAX)),
                ),
            ];
            stripe_items.push(env.alloc_map_from_pairs(&spairs)?);
        }
        let stripes_list = env.alloc_proper_list(&stripe_items)?;

        let total_mem_bytes = total_vm_heap_bytes
            .saturating_add(total_rust_bytes)
            .saturating_add(total_code_bytes);
        let mem_pairs = [
            (
                env.intern_atom("processes_bytes")?,
                env.alloc_i64(i64::try_from(total_vm_heap_bytes).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("native_rust_bytes")?,
                env.alloc_i64(i64::try_from(total_rust_bytes).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("code_bytes")?,
                env.alloc_i64(i64::try_from(total_code_bytes).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("total_vm_bytes")?,
                env.alloc_i64(i64::try_from(total_mem_bytes).unwrap_or(i64::MAX)),
            ),
            (env.intern_atom("origin_alloc_stripes")?, stripes_list),
        ];
        let mem_map = env.alloc_map_from_pairs(&mem_pairs)?;

        let mut proc_items = Vec::with_capacity(rows.len());
        for row in rows {
            let reg_w = match row.reg_name {
                Some(ref name) => env.intern_atom(name)?,
                None => env.intern_atom("undefined")?,
            };
            let mfa_w = match row.mfa {
                Some((m, f, a)) => {
                    let m_name = inner
                        .atoms
                        .resolve(m)
                        .unwrap_or_else(|| "unknown".to_owned());
                    let f_name = inner
                        .atoms
                        .resolve(f)
                        .unwrap_or_else(|| "unknown".to_owned());
                    let m_atom = env.intern_atom(&m_name)?;
                    let f_atom = env.intern_atom(&f_name)?;
                    let a_word = env.alloc_i64(a);
                    env.alloc_tuple(&[m_atom, f_atom, a_word])?
                }
                None => env.intern_atom("undefined")?,
            };
            let home_w = match row.home {
                Some(h) => env.intern_atom(h)?,
                None => env.intern_atom("undefined")?,
            };
            let type_w = match row.native_type {
                Some(ref t) => env.intern_atom(t)?,
                None => env.intern_atom("undefined")?,
            };
            let p_pairs = [
                (env.intern_atom("pid")?, row.pid),
                (
                    env.intern_atom("pid_str")?,
                    env.alloc_bytes(row.pid_str.as_bytes())?,
                ),
                (env.intern_atom("registered_name")?, reg_w),
                (env.intern_atom("status")?, env.intern_atom(row.status)?),
                (
                    env.intern_atom("executing_us")?,
                    env.alloc_i64(i64::try_from(row.executing_us).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("memory_bytes")?,
                    env.alloc_i64(i64::try_from(row.memory_bytes).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("vm_heap_bytes")?,
                    env.alloc_i64(i64::try_from(row.vm_heap_bytes).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("rust_heap_bytes")?,
                    env.alloc_i64(i64::try_from(row.rust_heap_bytes).unwrap_or(i64::MAX)),
                ),
                (
                    env.intern_atom("mailbox_len")?,
                    env.alloc_i64(i64::try_from(row.mailbox_len).unwrap_or(i64::MAX)),
                ),
                (env.intern_atom("current_function")?, mfa_w),
                (
                    env.intern_atom("is_native")?,
                    env.intern_atom(if row.is_native { "true" } else { "false" })?,
                ),
                (env.intern_atom("home")?, home_w),
                (env.intern_atom("native_type")?, type_w),
            ];
            proc_items.push(env.alloc_map_from_pairs(&p_pairs)?);
        }
        let procs_list = env.alloc_proper_list(&proc_items)?;

        #[cfg_attr(not(feature = "grains"), allow(unused_mut))]
        let mut top_pairs = vec![
            (env.intern_atom("schedulers")?, scheds_list),
            (env.intern_atom("memory")?, mem_map),
            (env.intern_atom("processes")?, procs_list),
            (
                env.intern_atom("total_processes")?,
                env.alloc_i64(i64::try_from(total_processes).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("native_processes")?,
                env.alloc_i64(i64::try_from(total_native_processes).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("total_reductions")?,
                env.alloc_i64(i64::try_from(total_reds).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("run_queue")?,
                env.alloc_i64(i64::try_from(total_run_queue).unwrap_or(i64::MAX)),
            ),
        ];
        #[cfg(feature = "grains")]
        if opts.grains {
            let grain_host = crate::grain_host::GrainHost::get_or_init(host.node.core());
            grain_host.beam.bind_atoms(&inner.atoms);
            let g_map = crate::grain_beam::alloc_grain_info_map_on_bif(
                env,
                &grain_host,
                &inner.nodes,
                opts.limit,
            )?;
            top_pairs.push((env.intern_atom("grains")?, g_map));
        }
        env.alloc_map_from_pairs(&top_pairs)
    })();

    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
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
                reentrant: None,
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
register_bif!(cbif_dreamvm_top_0, impl_dreamvm_top_0, "dreamvm", "top", 0);
register_bif!(cbif_dreamvm_top_1, impl_dreamvm_top_1, "dreamvm", "top", 1);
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
        cbif_dreamvm_top_0 as *const (),
        cbif_dreamvm_top_1 as *const (),
        cbif_dreamvm_native_info_0 as *const (),
        cbif_dreamvm_native_info_1 as *const (),
        cbif_dreamvm_native_resource_info_0 as *const (),
        cbif_dreamvm_native_resource_info_1 as *const (),
    ])
    .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn limits_beyond_the_native_width_saturate_instead_of_wrapping() {
        assert_eq!(saturate(70_000, u16::MAX), u16::MAX);
        assert_eq!(saturate(i64::MAX, u32::MAX), u32::MAX);
        assert_eq!(saturate(42, u16::MAX), 42);
        assert_eq!(
            saturate(i64::MAX, usize::MAX),
            usize::try_from(i64::MAX).unwrap_or(usize::MAX)
        );
    }

    #[test]
    fn a_published_snapshot_replaces_the_old_file_and_leaves_no_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snap.cbor");
        std::fs::write(&path, b"old complete snapshot").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        // A second name for the old file keeps seeing the old bytes: the new
        // snapshot replaced the file, it was not written over it in place.
        #[cfg(unix)]
        std::fs::hard_link(&path, dir.path().join("held")).unwrap();
        write_snapshot_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        #[cfg(unix)]
        {
            assert_eq!(
                std::fs::read(dir.path().join("held")).unwrap(),
                b"old complete snapshot"
            );
            std::fs::remove_file(dir.path().join("held")).unwrap();
        }
        assert_eq!(entries(dir.path()), ["snap.cbor"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
        }
    }

    #[test]
    fn a_failed_publication_leaves_the_destination_and_no_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        // A directory cannot be replaced by a file: the write fails after the
        // staging file is complete, which is the late failure `fs::write`
        // would have left half-written at the destination.
        let destination = dir.path().join("snap.cbor");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("keep"), b"prior").unwrap();
        assert!(write_snapshot_file(&destination, b"new").is_err());
        assert_eq!(std::fs::read(destination.join("keep")).unwrap(), b"prior");
        assert_eq!(entries(dir.path()), ["snap.cbor"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_destination_is_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.cbor");
        let link = dir.path().join("link.cbor");
        std::fs::write(&target, b"old").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_snapshot_file(&link, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_destination_is_created_through_the_link() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let link = dir.path().join("link.cbor");
        // A relative target resolves against the link's directory.
        std::os::unix::fs::symlink("sub/real.cbor", &link).unwrap();
        write_snapshot_file(&link, b"new").unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("sub/real.cbor")).unwrap(),
            b"new"
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(entries(&dir.path().join("sub")), ["real.cbor"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_loop_destination_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        assert!(write_snapshot_file(&a, b"new").is_err());
        assert!(
            std::fs::symlink_metadata(&a)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn an_occupied_staging_path_is_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join(".snap.tmp");
        std::fs::write(&staged, b"someone else's").unwrap();
        let err = publish_staged(&staged, &dir.path().join("snap.cbor"), b"new").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&staged).unwrap(), b"someone else's");
    }

    #[cfg(unix)]
    #[test]
    fn staging_is_never_more_permissive_than_the_snapshot_it_replaces() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private.cbor");
        std::fs::write(&private, b"old").unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o600)).unwrap();
        let existing = std::fs::metadata(&private).unwrap();
        let staged = create_staging(&dir.path().join(".private.tmp"), Some(&existing)).unwrap();
        // Checked on the empty staging file, before any snapshot byte exists.
        assert_eq!(staged.metadata().unwrap().permissions().mode() & 0o077, 0);
        let fresh = create_staging(&dir.path().join(".fresh.tmp"), None).unwrap();
        assert_eq!(fresh.metadata().unwrap().permissions().mode() & 0o077, 0);
        write_snapshot_file(&private, b"new").unwrap();
        assert_eq!(
            std::fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_trailing_separator_destination_is_rejected_without_creating_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let trailing = format!("{}/", dir.path().join("missing").display());
        let err = write_snapshot_file(std::path::Path::new(&trailing), b"new").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::IsADirectory);
        assert!(!dir.path().join("missing").exists());
    }
}
