//! `dreamvm:native_info/0,1` -- the native-tier lens (v0.8 E3).
//!
//! The point-in-time introspection surface for DREAM's native (Rust-tier)
//! processes: which pids are native, what kind each is, where its body runs,
//! and its momentary pending state. It is the `dreamvm:*` companion of
//! `process_info` -- where `process_info` answers the BEAM-visible fields on a
//! native pid (per `08-observability.md`), `native_info` answers the
//! native-only fields that have no BEAM analogue.
//!
//! This is homed in `dreamvm-interp` (layer 7), NOT in the `dreamvm-bif-erlang`
//! (layer 6) `dreamvm_mod` where its siblings (`resource_info`, `build_info`,
//! `blocking_pool_info`) live, because it aggregates two layer-7-reachable
//! sources a layer-6 BIF body cannot see: the code server's observed NIF
//! interceptions and the native-import registry's dangling imports (the E2
//! layering breadcrumb). It mirrors `dispatch::runtime_system_info`'s
//! `erlang:system_info/1` interception precedent exactly: a runtime-BIF
//! interception threaded the `ProcessBifCtx`, gated by
//! [`super::super::runtime_bif_may_intercept`] and routed from
//! [`super::super::dispatch_runtime_bif`].
//!
//! Honesty posture (`08-observability.md`): a marked sentinel beats a plausible
//! lie. `rust_memory` is the atom `unknown` (no per-process system-heap
//! attribution at v1); `resources` is `[]` (resource ownership is not attributed
//! per-process -- the node-wide counts live in `dreamvm:resource_info/0`);
//! `crate` is the atom `unknown` for an unrecognised native type rather than a
//! guessed crate. Nothing here is fabricated.

use dreamvm_error::Exception;
use dreamvm_process::{Process, ProcessStatus};
use dreamvm_term::{ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid};

use crate::ProcessBifCtx;

/// The module atom `install_rust_host` stamps onto a native pid's
/// `initial_call` (`{dreamvm_native, TypeName, 0}`). The middle element is the
/// E3 native TypeName.
const NATIVE_MODULE: &str = "dreamvm_native";

/// The per-page cap on `native_info/0` enumeration. The verb contract
/// (`08-observability.md`) bounds enumeration verbs so neither a REPL user nor a
/// future agent can materialise an unbounded term by walking a large node; the
/// underlying scan is O(n_processes) but the RESULT is capped and continued.
const NATIVE_INFO_PAGE: usize = 256;

/// The opaque continuation head returned by `native_info/0` and consumed by
/// `native_info/1`, mirroring `ets:select/1`'s continuation shape: a fresh
/// `native_info/0` starts the walk, `native_info(Continuation)` resumes it.
const CONT_TAG: &str = "$dreamvm_native_info_cont";

/// The `dreamvm:*` names this layer-7 lens owns, each with its stability tier.
///
/// This is the SINGLE SOURCE OF TRUTH for the interception, not a mirror of it:
/// [`super::super::runtime_bif_may_intercept`] answers from this table, so a
/// name absent here is not intercepted at all. `cargo xtask surface-inventory`
/// reads the same table to render the E3b surface page -- an interception can
/// therefore never ship without a tier, and the page can never drift from the
/// gate.
///
/// The tiers carry the `09-acceptance.md` gate-4 vocabulary
/// (experimental / candidate / stable); `native_info` is `experimental` because
/// its paged-continuation shape is one release old and its per-process
/// descriptor is still growing (`08-observability.md`).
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

/// The E3 native TypeName for a process, or `None` if it is not a native pid.
///
/// Two markers make a pid native, matching the two spawn paths:
/// - `flags.is_fiber` -- a fiber process (its synthetic `dreamvm_fiber:boot/1`
///   `initial_call` does NOT carry the `dreamvm_native` stamp, so the fiber flag
///   is the authoritative marker);
/// - `initial_call == {dreamvm_native, TypeName, 0}` -- every host installed
///   through `Scheduler::install_rust_host` (gen_server / supervisor / async /
///   thread + the system-host roles).
fn native_type_of(proc: &Process) -> Option<String> {
    if proc.flags.is_fiber {
        return Some("fiber".to_string());
    }
    match proc.initial_call.as_ref() {
        Some((m, f, _)) if m.atom().as_str() == NATIVE_MODULE => {
            Some(f.atom().as_str().to_string())
        }
        _ => None,
    }
}

/// `home => scheduler | host_runtime`: WHERE a native type's body runs. A fiber
/// is polled in-scheduler (permanently `TrapWaiting`, R5-pinned, driven on the
/// scheduler thread via `poll_fiber_trap`); every other native tier runs in the
/// `dreamvm-host-runtime` layer (tokio-driven gen_server / async / thread tasks
/// and the drive-pass-driven system hosts). A real structural property of the
/// tier, not a fabricated field.
fn native_home(type_name: &str) -> &'static str {
    match type_name {
        "fiber" => "scheduler",
        _ => "host_runtime",
    }
}

/// `crate` -- the DREAM crate a native type's code lives in, as
/// `#{name => Binary, version => Binary}`, or the atom `unknown` for an
/// unrecognised type (no guessing -- the no-fabrication rule). The version is
/// the DREAM workspace version (every first-party crate versions together).
///
/// This reports the TIER crate, not a third-party consumer crate: a ported
/// native crate runs AS one of these tiers, so the honest answer to "what native
/// code executes this pid" at the tier boundary is the tier crate. Per-consumer
/// attribution is not tracked at v1 (the same posture as `rust_memory`).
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

/// `pending => none | trap | await`: the momentary deschedule state, derived
/// from the real park machinery (never a guess). The A5 native mailbox-await
/// takes precedence (it is the native-await seam), then a blocking-I/O trap,
/// then a parked fiber (awaiting its resume condition), else `none`.
fn native_pending(proc: &Process) -> &'static str {
    if proc.mailbox_await.is_some() {
        "await"
    } else if proc.status == ProcessStatus::TrapWaiting && proc.pending_trap.is_some() {
        "trap"
    } else if proc.flags.is_fiber && proc.fiber_park().is_some() {
        "await"
    } else {
        "none"
    }
}

/// This VM's dangling native imports as
/// `[#{module => B, function => B, arity => N}]`. Populated after a breaking
/// reload leaves a `#[import]` target absent (`06-imports.md`); empty on a
/// healthy node.
fn dangling_imports_term(ctx: &ProcessBifCtx<'_>) -> Term {
    let mut list = Term::nil();
    let dangling = ctx
        .native_imports
        .as_deref()
        .map(|state| state.dangling_imports())
        .unwrap_or_default();
    for reg in dangling.into_iter().rev() {
        let entry = Term::map_from_pairs(vec![
            (atom("module"), binary(reg.module)),
            (atom("function"), binary(reg.function)),
            (atom("arity"), Term::int(reg.arity as i64)),
        ]);
        list = Term::cons(entry, list);
    }
    list
}

/// The node-wide observed NIF interceptions (the code server's load-time
/// fake-ok set) as `[Binary]` of package names. The second of the two E3
/// aggregation sources (the C4 breadcrumb); read off `ctx.code_server` under
/// the same lock the `system_info(loaded)` arm uses.
fn nif_interceptions_term(ctx: &ProcessBifCtx<'_>) -> Term {
    let guard = ctx
        .code_server
        .as_deref()
        .map(|mu| mu.lock().expect("code server lock poisoned"));
    let mut names: Vec<&str> = guard
        .as_deref()
        .map(|s| s.observed_nif_interceptions().iter().copied().collect())
        .unwrap_or_default();
    // Stable order for a deterministic, diff-friendly surface.
    names.sort_unstable();
    let mut list = Term::nil();
    for name in names.into_iter().rev() {
        list = Term::cons(binary(name), list);
    }
    list
}

/// Collect the native pids in a stable (pid-sorted) order, paired with their
/// TypeName. Full O(n_processes) scan; the caller pages the RESULT.
fn collect_natives(ctx: &ProcessBifCtx<'_>) -> Vec<(ErlPid, String)> {
    let mut natives: Vec<(ErlPid, String)> = ctx
        .table
        .iter_pids()
        .filter_map(|pid| {
            let ty = ctx.table.get(&pid).and_then(native_type_of)?;
            Some((pid, ty))
        })
        .collect();
    natives.sort_by(|a, b| a.0.cmp(&b.0));
    natives
}

/// Build the `native_info/0`-style page `{Page, Continuation}` starting at
/// `offset` into the pid-sorted native list. `Page` is a list of
/// `{Pid, TypeAtom}`; `Continuation` is `'$end_of_natives'` when the walk is
/// complete, else `{'$dreamvm_native_info_cont', NextOffset}`.
fn page_from(ctx: &ProcessBifCtx<'_>, offset: usize) -> Term {
    let natives = collect_natives(ctx);
    let end = (offset + NATIVE_INFO_PAGE).min(natives.len());
    let slice = natives.get(offset..end).unwrap_or(&[]);

    let mut page = Term::nil();
    for (pid, ty) in slice.iter().rev() {
        let entry = Term::tuple(vec![
            Term::pid(dreamvm_term::Pid::new(pid.clone())),
            atom(ty),
        ]);
        page = Term::cons(entry, page);
    }

    let continuation = if end >= natives.len() {
        atom("$end_of_natives")
    } else {
        Term::tuple(vec![atom(CONT_TAG), Term::int(end as i64)])
    };
    Term::tuple(vec![page, continuation])
}

/// Build the per-pid `native_info/1` lens map for a native pid, or `undefined`
/// if `pid` is not a native process (or is not live). A non-native but live pid
/// answers `undefined` -- a legitimate query, not an error -- exactly as
/// `dreamvm:resource_info/1` answers `undefined` for an unregistered type.
fn pid_lens(ctx: &ProcessBifCtx<'_>, pid: &ErlPid) -> Term {
    let ty = match ctx.table.get(pid).and_then(native_type_of) {
        Some(ty) => ty,
        None => return atom("undefined"),
    };
    let proc = ctx.table.get(pid).expect("native pid observed just above");
    let pending = native_pending(proc);

    Term::map_from_pairs(vec![
        (atom("type"), atom(&ty)),
        (atom("home"), atom(native_home(&ty))),
        (atom("crate"), native_crate(&ty)),
        // No per-process system-heap attribution at v1 (an opt-in
        // counting-allocator build can upgrade this later, never by default).
        (atom("rust_memory"), atom("unknown")),
        (atom("pending"), atom(pending)),
        // Resource ownership is not attributed per-process at v1; the node-wide
        // counts live in `dreamvm:resource_info/0`.
        (atom("resources"), Term::nil()),
        // The two-source node-wide native-health aggregation (the C4
        // breadcrumb): surfaced on the native lens because "which native imports
        // are broken" is exactly the question a native pid's failing call raises.
        (atom("dangling_imports"), dangling_imports_term(ctx)),
        (atom("nif_interceptions"), nif_interceptions_term(ctx)),
    ])
}

/// `dreamvm:native_info/0,1` interception.
///
/// Cost classes (the `08-observability.md` verb contract -- every verb carries
/// one):
/// - `native_info/0`: **O(n_processes)** table scan; the RESULT is bounded to
///   [`NATIVE_INFO_PAGE`] entries with a continuation.
/// - `native_info(Pid)`: **O(1)** process lookup + O(dangling_imports) +
///   O(interceptions) node-wide reads (both small, registry-bounded).
/// - `native_info(Continuation)`: same class as `native_info/0`.
///
/// Returns `None` for any `(func_name, arity)` outside `native_info/{0,1}` so
/// the caller falls through to the layer-6 `dreamvm_mod` BIF table (where
/// `resource_info` / `build_info` / `blocking_pool_info` live).
pub(crate) fn dispatch(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &ProcessBifCtx<'_>,
) -> Option<Result<Term, Exception>> {
    match (func_name, arity) {
        ("native_info", 0) => Some(Ok(page_from(ctx, 0))),
        ("native_info", 1) => Some(native_info_1(&args[0], ctx)),
        _ => None,
    }
}

/// `native_info/1`: polymorphic on its argument (the `ets:select/1` idiom).
/// A pid is the per-pid lens; the opaque `{'$dreamvm_native_info_cont', N}`
/// continuation resumes a `native_info/0` walk; anything else is `badarg`.
fn native_info_1(arg: &Term, ctx: &ProcessBifCtx<'_>) -> Result<Term, Exception> {
    match arg.view() {
        ReprView::Pid(pid) => Ok(pid_lens(ctx, pid.inner())),
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == CONT_TAG) =>
        {
            match elems[1].view() {
                ReprView::Int(n) if n >= 0 => Ok(page_from(ctx, n as usize)),
                _ => Err(Exception::badarg_no_interner()),
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProcessBifCtx;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{AtomIndex, Pid, ReprView};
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
    fn stamp_native(table: &mut ProcessTable, pid: &ErlPid, type_name: &str) {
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
        let (page, cont) = page_parts(&dispatch("native_info", 0, &[], &ctx).unwrap().unwrap());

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

    /// native_info(Pid) on a host reports the full 08 shape with honest
    /// sentinels; the fiber reports the scheduler home + dreamvm-fiber crate.
    #[test]
    fn native_info_1_pid_lens_shape() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let host = table.spawn(SpawnOpts::default());
        let fiber = table.spawn(SpawnOpts::default());
        let plain = table.spawn(SpawnOpts::default());
        stamp_native(&mut table, &host, "gen_server");
        table.get_mut(&fiber).unwrap().flags.is_fiber = true;

        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);

        let host_term = Term::pid(Pid::new(host.clone()));
        let lens = dispatch("native_info", 1, &[host_term], &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(map_get(&lens, "type"), atom("gen_server"));
        assert_eq!(map_get(&lens, "home"), atom("host_runtime"));
        assert_eq!(map_get(&lens, "rust_memory"), atom("unknown"));
        assert_eq!(map_get(&lens, "pending"), atom("none"));
        assert_eq!(map_get(&lens, "resources"), Term::nil());
        assert_eq!(map_get(&lens, "dangling_imports"), Term::nil());
        // crate => #{name => <<"dreamvm-host-runtime">>, version => _}
        let crate_map = map_get(&lens, "crate");
        assert_eq!(
            map_get(&crate_map, "name"),
            Term::binary(b"dreamvm-host-runtime".to_vec())
        );

        let fiber_term = Term::pid(Pid::new(fiber.clone()));
        let flens = dispatch("native_info", 1, &[fiber_term], &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(map_get(&flens, "type"), atom("fiber"));
        assert_eq!(map_get(&flens, "home"), atom("scheduler"));
        assert_eq!(
            map_get(&map_get(&flens, "crate"), "name"),
            Term::binary(b"dreamvm-fiber".to_vec())
        );

        // A live but non-native pid answers `undefined`, not an error.
        let plain_term = Term::pid(Pid::new(plain.clone()));
        let ans = dispatch("native_info", 1, &[plain_term], &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(ans, atom("undefined"));
    }

    /// A non-pid, non-continuation argument is `badarg`.
    #[test]
    fn native_info_1_rejects_garbage_arg() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let bt = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut table, &bt, &atoms);
        let res = dispatch("native_info", 1, &[Term::int(42)], &ctx).unwrap();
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
        assert_ne!(dangling_imports_term(&ctx), Term::nil());

        ctx.native_imports = Some(state_b);
        assert_eq!(dangling_imports_term(&ctx), Term::nil());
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

        let (page1, cont1) = page_parts(&dispatch("native_info", 0, &[], &ctx).unwrap().unwrap());
        assert_eq!(page1.len(), NATIVE_INFO_PAGE, "first page is capped");
        // cont1 = {'$dreamvm_native_info_cont', NATIVE_INFO_PAGE}
        let (page2, cont2) = page_parts(
            &dispatch("native_info", 1, std::slice::from_ref(&cont1), &ctx)
                .unwrap()
                .unwrap(),
        );
        assert_eq!(page2.len(), 40, "second page holds the remainder");
        assert_eq!(cont2, atom("$end_of_natives"), "the walk terminates");
    }
}
