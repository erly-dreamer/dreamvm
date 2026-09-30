//! Runtime support for `dreamvm:native_info/0,1`.
//!
//! The point-in-time introspection surface for DREAM's native (Rust-tier)
//! processes: which pids are native, what kind each is, where its body runs,
//! and its momentary pending state. It is the `dreamvm:*` companion of
//! `process_info` -- where `process_info` answers the BEAM-visible fields on a
//! native pid (per `08-observability.md`), `native_info` answers the
//! native-only fields that have no BEAM analogue.
//!
//! This lives in `dreamvm-interp` rather than the lower-layer
//! `dreamvm-bif-erlang` module because it reads two interpreter-owned sources:
//! the code server's observed NIF interceptions and the native-import
//! registry's dangling imports. It follows `runtime_system_info`'s
//! interception pattern: the dispatcher threads a `ProcessBifCtx`, gates it
//! with [`super::super::runtime_bif_may_intercept`], and routes it from
//! [`super::super::dispatch_runtime_bif`].
//!
//! Fields DREAM cannot measure use the atom `unknown`. This currently applies
//! to per-process system-heap memory, per-process resource attribution, and the
//! crate for an unrecognised native type. Node-wide resource counts remain
//! available through `dreamvm:resource_info/0`.

use dreamvm_error::Exception;
use dreamvm_resources::Resource;
#[cfg(test)]
use dreamvm_term::Pid;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::ProcessBifCtx;

/// The per-page cap on `native_info/0` enumeration. The underlying scan is
/// O(number of processes), but the returned term is bounded and continued.
const NATIVE_INFO_PAGE: usize = 256;

/// The opaque continuation head returned by `native_info/0` and consumed by
/// `native_info/1`, mirroring `ets:select/1`'s continuation shape: a fresh
/// `native_info/0` starts the walk, `native_info(Continuation)` resumes it.
const CONT_TAG: &str = "$dreamvm_native_info_cont";

/// The `dreamvm:*` names this runtime hook owns, with their stability tier.
///
/// This is the source of truth for the interception:
/// [`super::super::runtime_bif_may_intercept`] answers from this table, so a
/// name absent here is not intercepted at all. `cargo xtask surface-inventory`
/// reads the same table, keeping the generated surface inventory in sync.
///
/// `native_info` remains experimental because its per-process descriptor is
/// still growing.
pub(crate) const INTERCEPTS: &[(&str, u32, &str)] = &[
    ("native_info", 0, "experimental"),
    ("native_info", 1, "experimental"),
];

/// An untabled atom from a first-party name. The names here are compile-time
/// registry data (bounded by the native type set), never user input, so they
/// need no interner -- the same posture as `dreamvm_mod`'s helper.
fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("first-party atom is valid"))
}

/// A UTF-8 binary from a Rust string (crate names, import MFAs, interception
/// package names -- the modern Elixir-facing convention, matching
/// `dreamvm:build_info/0`).
fn binary(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}

/// `home => scheduler | host_runtime`: where a native type's body runs. A fiber
/// is polled on the scheduler thread through `poll_fiber_trap`; every other
/// native type runs through `dreamvm-host-runtime`.
fn native_home(type_name: &str) -> &'static str {
    match type_name {
        "fiber" => "scheduler",
        _ => "host_runtime",
    }
}

/// `crate` -- the DREAM crate a native type's code lives in, as
/// `#{name => Binary, version => Binary}`, or the atom `unknown` for an
/// unrecognised type. The version is the DREAM workspace version.
///
/// This reports the runtime-tier crate, not the application crate that defined
/// the service. Per-application attribution is not currently tracked.
fn native_crate(type_name: &str) -> Term {
    let name = match type_name {
        "fiber" => "dreamvm-fiber",
        "gen_server" | "supervisor" | "async" | "thread" | "net_kernel" | "erpc"
        | "file_server" | "device_driver" | "io_server" | "code_server" | "global" => {
            "dreamvm-host-runtime"
        }
        _ => return atom("unknown"),
    };
    Term::map_from_pairs(vec![
        (atom("name"), binary(name)),
        (atom("version"), binary(env!("CARGO_PKG_VERSION"))),
    ])
}

/// This VM's dangling native imports as
/// `[#{module => B, function => B, arity => N}]`. Populated after a breaking
/// reload leaves a `#[import]` target absent (`06-imports.md`); empty on a
/// healthy node.
fn dangling_imports_term(ctx: &ProcessBifCtx<'_>) -> (Term, u32) {
    let mut list = Term::nil();
    let dangling = ctx
        .native_imports
        .as_deref()
        .map(|state| state.dangling_imports())
        .unwrap_or_default();
    let visited = u32::try_from(dangling.len()).unwrap_or(u32::MAX);
    for reg in dangling.into_iter().rev() {
        let entry = Term::map_from_pairs(vec![
            (atom("module"), binary(reg.module)),
            (atom("function"), binary(reg.function)),
            (atom("arity"), Term::int(reg.arity as i64)),
        ]);
        list = Term::cons(entry, list);
    }
    (list, visited)
}

/// The node-wide observed NIF interceptions (the code server's load-time
/// fake-ok set) as `[Binary]` of package names. This uses the same code-server
/// lock as the `system_info(loaded)` arm.
fn nif_interceptions_term(ctx: &ProcessBifCtx<'_>) -> (Term, u32) {
    let guard = ctx
        .code_server
        .as_deref()
        .map(|mu| mu.lock().expect("code server lock poisoned"));
    let mut names: Vec<&str> = guard
        .as_deref()
        .map(|s| s.observed_nif_interceptions().iter().copied().collect())
        .unwrap_or_default();
    let visited = u32::try_from(names.len()).unwrap_or(u32::MAX);
    // Stable order for a deterministic, diff-friendly surface.
    names.sort_unstable();
    let mut list = Term::nil();
    for name in names.into_iter().rev() {
        list = Term::cons(binary(name), list);
    }
    (list, visited)
}

/// Collect the native pids in a stable (pid-sorted) order, paired with their
/// type name. This scans the resident set; the caller pages the result.
fn collect_natives(ctx: &ProcessBifCtx<'_>) -> (Vec<(dreamvm_term::Pid, Atom)>, u32) {
    let visited = u32::try_from(ctx.resident_ops.resident_count()).unwrap_or(u32::MAX);
    let mut natives: Vec<(dreamvm_term::Pid, Atom)> = ctx
        .resident_ops
        .native_residents()
        .into_iter()
        .map(|resident| (resident.pid, resident.type_name))
        .collect();
    natives.sort_by_key(|a| a.0.to_erly());
    (natives, visited)
}

struct NativePage {
    term: Term,
    visited: u32,
}

struct NativeInfoSnapshot {
    natives: Vec<(dreamvm_term::Pid, Atom)>,
}

/// Build the `native_info/0`-style page `{Page, Continuation}` starting at
/// `offset` into the pid-sorted native list. `Page` is a list of
/// `{Pid, TypeAtom}`; `Continuation` is `'$end_of_natives'` when the walk is
/// complete, else an opaque snapshot resource plus its next offset.
fn page_from_snapshot(
    natives: &[(dreamvm_term::Pid, Atom)],
    snapshot: &Resource<NativeInfoSnapshot>,
    offset: usize,
    visited: u32,
) -> NativePage {
    let end = (offset + NATIVE_INFO_PAGE).min(natives.len());
    let slice = natives.get(offset..end).unwrap_or(&[]);

    let mut page = Term::nil();
    for (pid, ty) in slice.iter().rev() {
        let entry = Term::tuple(vec![Term::pid(pid.clone()), Term::atom(ty.clone())]);
        page = Term::cons(entry, page);
    }

    let continuation = if end >= natives.len() {
        atom("$end_of_natives")
    } else {
        Term::tuple(vec![
            atom(CONT_TAG),
            Term::resource(snapshot.as_resource_ref()),
            Term::int(end as i64),
        ])
    };
    NativePage {
        term: Term::tuple(vec![page, continuation]),
        visited,
    }
}

/// Result of a native-metadata intercept and its operation-observed work.
///
/// There is no OTP cost to copy for this DREAM-only API. Enumeration follows
/// the same contract as `persistent_term:get/0`: one additional reduction per
/// entry the implementation visits. Point lookups keep the call baseline plus
/// any node-wide metadata entries copied into their result.
pub(crate) struct NativeInfoDispatch {
    pub(crate) result: Result<Term, Exception>,
    pub(crate) extra_reductions: u32,
}

/// Build the per-pid `native_info/1` lens map for a native pid, or `undefined`
/// if `pid` is not a native process (or is not live). A non-native but live pid
/// answers `undefined` -- a legitimate query, not an error -- exactly as
/// `dreamvm:resource_info/1` answers `undefined` for an unregistered type.
fn pid_lens(ctx: &ProcessBifCtx<'_>, pid: &dreamvm_term::Pid) -> (Term, u32) {
    let resident = match ctx.resident_ops.native_resident(pid) {
        Some(resident) => resident,
        None => return (atom("undefined"), 0),
    };
    let ty = resident.type_name.as_str();
    let pending = resident.pending;
    let (dangling_imports, dangling_visited) = dangling_imports_term(ctx);
    let (nif_interceptions, interceptions_visited) = nif_interceptions_term(ctx);

    (
        Term::map_from_pairs(vec![
            (atom("type"), atom(ty)),
            (atom("home"), atom(native_home(ty))),
            (atom("crate"), native_crate(ty)),
            // DREAM does not attribute system-heap memory to individual processes.
            (atom("rust_memory"), atom("unknown")),
            (atom("pending"), atom(pending)),
            // Resource ownership is not attributed per-process. An empty list would
            // look like a measured zero, so use the same explicit sentinel as the
            // unavailable memory measurement.
            (atom("resources"), atom("unknown")),
            // These node-wide fields help diagnose native calls even though their
            // values are not specific to this process.
            (atom("dangling_imports"), dangling_imports),
            (atom("nif_interceptions"), nif_interceptions),
        ]),
        dangling_visited.saturating_add(interceptions_visited),
    )
}

/// `dreamvm:native_info/0,1` interception.
///
/// Cost classes:
/// - `native_info/0`: **O(n_processes)** table scan; the result is bounded to
///   [`NATIVE_INFO_PAGE`] entries with a continuation.
/// - `native_info(Pid)`: **O(1)** process lookup plus one reduction per
///   dangling-import and NIF-interception entry copied into its node-wide lens.
/// - `native_info(Continuation)`: **O(page_size)** snapshot read.
///
/// Returns `None` for any `(func_name, arity)` outside `native_info/{0,1}` so
/// the caller falls through to the layer-6 `dreamvm_mod` BIF table (where
/// `resource_info` / `build_info` / `blocking_pool_info` live).
pub(crate) fn dispatch(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &ProcessBifCtx<'_>,
) -> Option<NativeInfoDispatch> {
    match (func_name, arity) {
        ("native_info", 0) => {
            let (natives, visited) = collect_natives(ctx);
            let snapshot = Resource::new_unregistered(NativeInfoSnapshot { natives });
            let page = snapshot
                .with_value(|snapshot_value| {
                    page_from_snapshot(&snapshot_value.natives, &snapshot, 0, visited)
                })
                .expect("fresh native-info snapshot is open");
            Some(NativeInfoDispatch {
                result: Ok(page.term),
                extra_reductions: page.visited,
            })
        }
        ("native_info", 1) => Some(native_info_1(&args[0], ctx)),
        _ => None,
    }
}

/// `native_info/1`: polymorphic on its argument (the `ets:select/1` idiom).
/// A pid is the per-pid lens; the opaque snapshot continuation resumes a
/// `native_info/0` walk; anything else is `badarg`.
fn native_info_1(arg: &Term, ctx: &ProcessBifCtx<'_>) -> NativeInfoDispatch {
    match arg.view() {
        ReprView::Pid(pid) => {
            let (term, extra_reductions) =
                if pid.local_parts(ctx.services.identity_domain()).is_some() {
                    pid_lens(ctx, pid)
                } else {
                    (atom("undefined"), 0)
                };
            NativeInfoDispatch {
                result: Ok(term),
                extra_reductions,
            }
        }
        ReprView::Tuple(elems)
            if elems.len() == 3
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == CONT_TAG) =>
        {
            let Some(resource_ref) = elems[1].as_resource() else {
                return NativeInfoDispatch {
                    result: Err(Exception::badarg_no_interner()),
                    extra_reductions: 0,
                };
            };
            let ReprView::Int(offset) = elems[2].view() else {
                return NativeInfoDispatch {
                    result: Err(Exception::badarg_no_interner()),
                    extra_reductions: 0,
                };
            };
            let Ok(offset) = usize::try_from(offset) else {
                return NativeInfoDispatch {
                    result: Err(Exception::badarg_no_interner()),
                    extra_reductions: 0,
                };
            };
            let Ok(snapshot) = Resource::<NativeInfoSnapshot>::from_resource_ref(resource_ref)
            else {
                return NativeInfoDispatch {
                    result: Err(Exception::badarg_no_interner()),
                    extra_reductions: 0,
                };
            };
            match snapshot.with_value(|snapshot_value| {
                page_from_snapshot(
                    &snapshot_value.natives,
                    &snapshot,
                    offset,
                    snapshot_value
                        .natives
                        .len()
                        .saturating_sub(offset)
                        .min(NATIVE_INFO_PAGE)
                        .min(u32::MAX as usize) as u32,
                )
            }) {
                Ok(page) => NativeInfoDispatch {
                    result: Ok(page.term),
                    extra_reductions: page.visited,
                },
                Err(_) => NativeInfoDispatch {
                    result: Err(Exception::badarg_no_interner()),
                    extra_reductions: 0,
                },
            }
        }
        _ => NativeInfoDispatch {
            result: Err(Exception::badarg_no_interner()),
            extra_reductions: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProcessBifCtx;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::{FiberPark, ProcessTable, SpawnOpts};
    use dreamvm_term::{AtomIndex, ReprView};
    use std::sync::Arc;

    inventory::submit! {
        dreamvm_nif::imports::BeamImportRegistration {
            module: "native_info_isolation_target",
            function: "required",
            arity: 1,
            inline: false,
        }
    }

    /// Stamp `pid`'s `initial_call` to `{dreamvm_native, TypeName, 0}` -- the
    /// same shape `Scheduler::install_rust_host` writes for a host tier.
    fn stamp_native(table: &mut ProcessTable, pid: &Pid, type_name: &str) {
        let m = AtomIndex::pack(Atom::from_utf8(b"dreamvm_native").unwrap(), 0, 0);
        let f = AtomIndex::pack(Atom::from_utf8(type_name.as_bytes()).unwrap(), 0, 0);
        table.get_mut(pid).unwrap().initial_call = Some((m, f, 0));
    }

    /// Look up `key` in a map term.
    fn map_get(map: &Term, key: &str) -> Term {
        let wanted = atom(key);
        match map.view() {
            ReprView::Map(sm) => sm
                .as_slice()
                .iter()
                .find(|(k, _)| *k == wanted)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("key {key:?} not in map")),
            other => panic!("expected map, got {other:?}"),
        }
    }

    /// `{Page, Continuation}` splitter.
    fn page_parts(t: &Term) -> (Vec<Term>, Term) {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let mut items = Vec::new();
                let mut cur = elems[0].clone();
                while let ReprView::Cons(head, tail) = cur.view() {
                    items.push(head.clone());
                    cur = tail.clone();
                }
                (items, elems[1].clone())
            }
            other => panic!("expected {{page, cont}} tuple, got {other:?}"),
        }
    }

    fn result(dispatch: Option<NativeInfoDispatch>) -> Result<Term, Exception> {
        dispatch.expect("native_info is intercepted").result
    }

    /// native_info/0 enumerates exactly the native pids (a stamped host + a
    /// fiber), excludes a plain BEAM process, and terminates the walk.
    #[test]
    fn native_info_0_enumerates_only_native_pids() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let host = table.spawn(SpawnOpts::default());
        let fiber = table.spawn(SpawnOpts::default());
        let plain = table.spawn(SpawnOpts::default());
        stamp_native(&mut table, &host, "gen_server");
        table.get_mut(&fiber).unwrap().flags.is_fiber = true;
        let _ = plain; // left un-stamped: an ordinary BEAM process.

        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);
        let outcome = dispatch("native_info", 0, &[], &ctx).unwrap();
        assert_eq!(outcome.extra_reductions, 3, "every process was visited");
        let (page, cont) = page_parts(&outcome.result.unwrap());

        assert_eq!(page.len(), 2, "only the host + fiber are native");
        assert_eq!(
            cont,
            atom("$end_of_natives"),
            "the whole set fit in one page"
        );
        // Each entry is `{Pid, TypeAtom}`; collect the type atoms.
        let types: Vec<String> = page
            .iter()
            .map(|e| match e.view() {
                ReprView::Tuple(el) => match el[1].view() {
                    ReprView::Atom(a) => a.atom().as_str().to_string(),
                    _ => panic!("entry element 2 is a type atom"),
                },
                _ => panic!("entry is a 2-tuple"),
            })
            .collect();
        assert!(types.contains(&"gen_server".to_string()));
        assert!(types.contains(&"fiber".to_string()));
    }

    /// A host reports the complete process lens; a fiber reports its scheduler
    /// home and `dreamvm-fiber` crate.
    #[test]
    fn native_info_1_pid_lens_shape() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let host = table.spawn(SpawnOpts::default());
        let fiber = table.spawn(SpawnOpts::default());
        let plain = table.spawn(SpawnOpts::default());
        stamp_native(&mut table, &host, "gen_server");
        table.get_mut(&fiber).unwrap().flags.is_fiber = true;
        let host_term = Term::pid(table.resident_pid(&host).expect("host is resident"));
        let fiber_term = Term::pid(table.resident_pid(&fiber).expect("fiber is resident"));
        let plain_term = Term::pid(
            table
                .resident_pid(&plain)
                .expect("plain process is resident"),
        );

        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);

        let lens = result(dispatch("native_info", 1, &[host_term], &ctx)).unwrap();
        assert_eq!(map_get(&lens, "type"), atom("gen_server"));
        assert_eq!(map_get(&lens, "home"), atom("host_runtime"));
        assert_eq!(map_get(&lens, "rust_memory"), atom("unknown"));
        assert_eq!(map_get(&lens, "pending"), atom("none"));
        assert_eq!(map_get(&lens, "resources"), atom("unknown"));
        assert_eq!(map_get(&lens, "dangling_imports"), Term::nil());
        // crate => #{name => <<"dreamvm-host-runtime">>, version => _}
        let crate_map = map_get(&lens, "crate");
        assert_eq!(
            map_get(&crate_map, "name"),
            Term::binary(b"dreamvm-host-runtime".to_vec())
        );

        let flens = result(dispatch("native_info", 1, &[fiber_term], &ctx)).unwrap();
        assert_eq!(map_get(&flens, "type"), atom("fiber"));
        assert_eq!(map_get(&flens, "home"), atom("scheduler"));
        assert_eq!(
            map_get(&map_get(&flens, "crate"), "name"),
            Term::binary(b"dreamvm-fiber".to_vec())
        );

        // A live but non-native pid answers `undefined`, not an error.
        let ans = result(dispatch("native_info", 1, &[plain_term], &ctx)).unwrap();
        assert_eq!(ans, atom("undefined"));
    }

    #[test]
    fn native_pending_distinguishes_a_fiber_park_from_an_ordinary_trap() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let fiber = table.spawn(SpawnOpts::default());
        let trapped = table.spawn(SpawnOpts::default());

        for pid in [&fiber, &trapped] {
            let future: dreamvm_process::TrapFuture = Box::pin(async { Ok(Term::nil()) });
            assert!(table.install_pending_trap(pid, future));
        }
        let fiber_proc = table.get_mut(&fiber).expect("fiber exists");
        fiber_proc.flags.is_fiber = true;
        fiber_proc.set_fiber_park(FiberPark::Sleep { deadline_ms: 10 });
        stamp_native(&mut table, &trapped, "async");
        let fiber_term = Term::pid(table.resident_pid(&fiber).expect("fiber is resident"));
        let trapped_term = Term::pid(table.resident_pid(&trapped).expect("trap is resident"));

        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);

        let fiber_lens =
            result(dispatch("native_info", 1, &[fiber_term], &ctx)).expect("fiber lens succeeds");
        assert_eq!(map_get(&fiber_lens, "pending"), atom("await"));

        let trap_lens =
            result(dispatch("native_info", 1, &[trapped_term], &ctx)).expect("trap lens succeeds");
        assert_eq!(map_get(&trap_lens, "pending"), atom("trap"));
    }

    /// A non-pid, non-continuation argument is `badarg`.
    #[test]
    fn native_info_1_rejects_garbage_arg() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);
        let res = result(dispatch("native_info", 1, &[Term::int(42)], &ctx));
        assert!(res.is_err(), "an integer is not a pid or a continuation");
    }

    #[test]
    fn dangling_import_lens_reads_only_the_active_vm_state() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let bt = ProcessBifTable::new();
        let state_a = Arc::new(dreamvm_nif::imports::NativeImportState::new(false));
        let state_b = Arc::new(dreamvm_nif::imports::NativeImportState::new(false));
        state_a.revalidate_module("native_info_isolation_target", |_, _, _| {
            dreamvm_nif::imports::ImportTargetStatus::MissingExport
        });

        let mut ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);
        ctx.native_imports = Some(state_a);
        let (dangling, visited) = dangling_imports_term(&ctx);
        assert_ne!(dangling, Term::nil());
        assert_eq!(visited, 1, "the one dangling import is charged once");

        ctx.native_imports = Some(state_b);
        assert_eq!(dangling_imports_term(&ctx).0, Term::nil());
    }

    /// A native set larger than one page is walked via the continuation the
    /// first `native_info/0` hands back to `native_info/1`.
    #[test]
    fn native_info_pages_via_continuation() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let total = NATIVE_INFO_PAGE + 40;
        for _ in 0..total {
            let pid = table.spawn(SpawnOpts::default());
            stamp_native(&mut table, &pid, "async");
        }
        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);

        let first = dispatch("native_info", 0, &[], &ctx).unwrap();
        assert_eq!(first.extra_reductions, total as u32);
        let (page1, cont1) = page_parts(&first.result.unwrap());
        assert_eq!(page1.len(), NATIVE_INFO_PAGE, "first page is capped");
        drop(ctx);
        for _ in 0..10 {
            let pid = table.spawn(SpawnOpts::default());
            stamp_native(&mut table, &pid, "thread");
        }
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);

        // The continuation owns the point-in-time snapshot. Later processes
        // neither force a process-table rescan nor appear in its remaining page.
        let second = dispatch("native_info", 1, std::slice::from_ref(&cont1), &ctx).unwrap();
        assert_eq!(second.extra_reductions, 40);
        let (page2, cont2) = page_parts(&second.result.unwrap());
        assert_eq!(page2.len(), 40, "second page holds the remainder");
        assert_eq!(cont2, atom("$end_of_natives"), "the walk terminates");
    }
}


/// Ready caller build and the operation-observed work charged at settlement.
#[cfg(feature = "term-heap-kernel-migration")]
pub struct SelectedNativeInfoBuild {
    /// Allocation-complete semantic result plan, retaining any continuation.
    pub plan: dreamvm_term::PreparedTermBuildPlan,
    /// Extra reductions, before the active scheduler policy multiplier.
    pub extra_reductions: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoPage {
    rows: Vec<(dreamvm_term::Pid, Atom)>,
    continuation: Option<(dreamvm_term::ResourceRef, usize)>,
    reductions: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeInfoPage {
    fn capture(
        snapshot: &dreamvm_resources::Resource<dreamvm_process::process_bif::SelectedNativeInfoSnapshot>,
        offset: usize,
        visited: Option<u32>,
    ) -> Result<Self, dreamvm_bif_traits::ExceptionSpec> {
        use dreamvm_bif_traits::ExceptionSpec;
        snapshot.with_value(|snapshot_value| {
            let rows = snapshot_value.rows();
            let end = offset.saturating_add(NATIVE_INFO_PAGE).min(rows.len());
            let page = rows.get(offset..end).unwrap_or(&[]);
            let mut copied = Vec::new();
            copied.try_reserve_exact(page.len()).map_err(|_| ExceptionSpec::SystemLimit)?;
            copied.extend(page.iter().cloned());
            Ok(Self {
                rows: copied,
                continuation: (end < rows.len()).then(|| (snapshot.as_resource_ref(), end)),
                reductions: visited.unwrap_or_else(|| u32::try_from(page.len()).unwrap_or(u32::MAX)),
            })
        }).map_err(|_| ExceptionSpec::Badarg)?
    }

    fn write(&self, builder: &mut dreamvm_term::TermBuilder<'_>) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        let mut list = builder.nil()?;
        for (pid, kind) in self.rows.iter().rev() {
            let pid = builder.pid(pid.clone())?;
            let kind = builder.atom(kind.clone())?;
            let entry = builder.tuple(&[pid, kind])?;
            list = builder.cons(entry, list)?;
        }
        let continuation = match &self.continuation {
            None => builder.atom(Atom::known("$end_of_natives"))?,
            Some((resource, offset)) => {
                let tag = builder.atom(Atom::known(CONT_TAG))?;
                let resource = builder.resource(resource.clone())?;
                let offset = builder.small(i64::try_from(*offset).map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Capacity)?)?;
                builder.tuple(&[tag, resource, offset])?
            }
        };
        let result = builder.tuple(&[list, continuation])?;
        builder.select_result(result)
    }
}

/// Prepare one immutable page without another resident scan.
///
/// # Errors
/// Returns `badarg` for a closed snapshot, `system_limit` for allocation or
/// capacity refusal, and a runtime failure for an invalid build invariant.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn prepare_selected_native_info_page(
    snapshot: &dreamvm_resources::Resource<dreamvm_process::process_bif::SelectedNativeInfoSnapshot>,
    offset: usize,
    visited: Option<u32>,
) -> Result<SelectedNativeInfoBuild, dreamvm_bif_traits::ExceptionSpec> {
    let page = SelectedNativeInfoPage::capture(snapshot, offset, visited)?;
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _roots| page.write(builder))
        .map_err(|rejection| match rejection {
            dreamvm_term::RegionSetTermBuildRejection::Allocation | dreamvm_term::RegionSetTermBuildRejection::Capacity => dreamvm_bif_traits::ExceptionSpec::SystemLimit,
            _ => dreamvm_bif_traits::ExceptionSpec::RustPanic,
        })?;
    Ok(SelectedNativeInfoBuild { plan, extra_reductions: page.reductions })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoPageResume { page: std::sync::Arc<SelectedNativeInfoPage> }

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for SelectedNativeInfoPageResume {
    fn resume(self: Box<Self>, context: &mut dreamvm_error::ResumeContext<'_>) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let page = self.page.clone();
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() { return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm); }
            page.write(builder)
        })
    }
}

/// Retain a completed page through caller destination refusals without rescans.
///
/// Operation-observed work is charged once by the existing completion wrapper.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn resume_selected_native_info_page(
    snapshot: dreamvm_resources::Resource<dreamvm_process::process_bif::SelectedNativeInfoSnapshot>,
    offset: usize,
    visited: Option<u32>,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    use dreamvm_bif_traits::ExceptionSpec;
    let (recipe, reductions): (Box<dyn dreamvm_error::ResumeRecipe + Send>, u32) = match SelectedNativeInfoPage::capture(&snapshot, offset, visited) {
        Ok(page) => { let reductions = page.reductions; (Box::new(SelectedNativeInfoPageResume { page: std::sync::Arc::new(page) }), reductions) }
        Err(error) => {
            let reason = match error { ExceptionSpec::Badarg => "badarg", ExceptionSpec::SystemLimit => "system_limit", _ => unreachable!("page capture has no build-invariant failure") };
            (dreamvm_error::resume::raise_build(dreamvm_error::Class::Error, move |builder| {
                let value = builder.atom(Atom::known(reason))?;
                builder.select_result(value)
            }), visited.unwrap_or(0))
        }
    };
    dreamvm_error::resume::with_reductions(recipe, reductions)
}

/// Node metadata read by the exact VM code service for one native PID lens.
///
/// The strings name registrations owned by that service. This immutable DTO
/// retains the observation through caller destination allocation retries.
#[cfg(feature = "term-heap-kernel-migration")]
pub struct SelectedNativeInfoMetadata {
    /// Dangling native imports, in registry order.
    pub dangling_imports: Vec<(&'static str, &'static str, u32)>,
    /// Observed NIF packages, sorted for deterministic diagnostics.
    pub nif_interceptions: Vec<&'static str>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoLens {
    resident: Option<dreamvm_process::NativeResidentSnapshot>,
    metadata: SelectedNativeInfoMetadata,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn diagnostic_binary<'build>(builder: &mut dreamvm_term::TermBuilder<'build>, text: &str)
    -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(text.len()).map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
    bytes.extend_from_slice(text.as_bytes());
    builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeInfoLens {
    fn write(&self, builder: &mut dreamvm_term::TermBuilder<'_>) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        let Some(resident) = &self.resident else {
            let value = builder.atom(Atom::known("undefined"))?;
            return builder.select_result(value);
        };
        let ty = resident.type_name.as_str();
        let type_value = builder.atom(resident.type_name.clone())?;
        let home = builder.atom(Atom::known(native_home(ty)))?;
        let pending = builder.atom(Atom::known(resident.pending))?;
        let unknown = builder.atom(Atom::known("unknown"))?;
        let crate_name = match ty {
            "fiber" => Some("dreamvm-fiber"),
            "gen_server" | "supervisor" | "async" | "thread" | "net_kernel" | "erpc"
            | "file_server" | "device_driver" | "io_server" | "code_server" | "global" => Some("dreamvm-host-runtime"),
            _ => None,
        };
        let crate_value = if let Some(name) = crate_name {
            let name = diagnostic_binary(builder, name)?;
            let version = diagnostic_binary(builder, env!("CARGO_PKG_VERSION"))?;
            let mut fields = [(Atom::known("name"), name), (Atom::known("version"), version)];
            fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            builder.ordered_atom_map(&fields)?
        } else { unknown };
        let mut dangling = builder.nil()?;
        for (module, function, arity) in self.metadata.dangling_imports.iter().rev() {
            let module = diagnostic_binary(builder, module)?;
            let function = diagnostic_binary(builder, function)?;
            let arity = builder.small(i64::from(*arity))?;
            let mut fields = [(Atom::known("module"), module), (Atom::known("function"), function), (Atom::known("arity"), arity)];
            fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let entry = builder.ordered_atom_map(&fields)?;
            dangling = builder.cons(entry, dangling)?;
        }
        let mut interceptions = builder.nil()?;
        for name in self.metadata.nif_interceptions.iter().rev() {
            let name = diagnostic_binary(builder, name)?;
            interceptions = builder.cons(name, interceptions)?;
        }
        let mut fields = [
            (Atom::known("type"), type_value), (Atom::known("home"), home),
            (Atom::known("crate"), crate_value), (Atom::known("rust_memory"), unknown),
            (Atom::known("pending"), pending), (Atom::known("resources"), unknown),
            (Atom::known("dangling_imports"), dangling), (Atom::known("nif_interceptions"), interceptions),
        ];
        fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let value = builder.ordered_atom_map(&fields)?;
        builder.select_result(value)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedNativeInfoLensResume { lens: std::sync::Arc<SelectedNativeInfoLens> }

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for SelectedNativeInfoLensResume {
    fn resume(self: Box<Self>, context: &mut dreamvm_error::ResumeContext<'_>) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let lens = self.lens.clone();
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() { return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm); }
            lens.write(builder)
        })
    }
}

/// Return one completed native PID observation without rereading its owners.
///
/// An absent native snapshot returns `undefined`. Node metadata work is charged
/// once, before the existing destination retry mechanism starts.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn resume_selected_native_info_lens(
    resident: Option<dreamvm_process::NativeResidentSnapshot>,
    metadata: SelectedNativeInfoMetadata,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    let reductions = u32::try_from(metadata.dangling_imports.len()).unwrap_or(u32::MAX)
        .saturating_add(u32::try_from(metadata.nif_interceptions.len()).unwrap_or(u32::MAX));
    let lens = std::sync::Arc::new(SelectedNativeInfoLens { resident, metadata });
    dreamvm_error::resume::with_reductions(Box::new(SelectedNativeInfoLensResume { lens }), reductions)
}
