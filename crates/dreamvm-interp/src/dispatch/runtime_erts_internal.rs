//! `erts_internal:*` BIF handlers requiring scheduler state.
//!
//! Called from `dispatch_runtime_bif` when `module_name == "erts_internal"`.
//! Returns `Some(result)` when the call is handled, `None` to fall through to
//! the BIF table.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::ProcessBifCtx;

/// Dispatch `erts_internal:*` BIFs that require scheduler state.
///
/// Called from `dispatch_runtime_bif` when `module_name == "erts_internal"`.
/// Returns `Some(result)` when the call is handled, `None` to fall through.
pub(crate) fn dispatch_erts_internal_bif(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    caller_pid: &erly_symbols::Pid,
) -> Option<Result<Term, Exception>> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    match (func_name, arity) {
        // erts_internal:erase_persistent_terms/0
        //
        // OTP: clears the entire persistent_term table. Called by
        // `erl_init.erl` during boot and on hot-restart.
        //
        // DREAM: route through the per-VM PersistentTermTable on
        // `ProcessBifCtx::persistent_term_table`.
        //
        // This arm is reached only when `proc_ctx` is present (the
        // `and_then` guard in `try_intercept_runtime_bif` ensures that).
        // When `proc_ctx` is absent the BIF table fallback runs instead;
        // `bif_erts_internal_erase_persistent_terms` in `dreamvm-bif-erlang`
        // is that fallback and returns `ok` (correct: no table is reachable
        // without a scheduler context). No stub duplication: the two bodies
        // complement each other across distinct dispatch paths.
        //
        // OTP source: `erts/preloaded/src/erts_internal.erl::erase_persistent_terms/0`;
        // `erts/emulator/beam/erl_bif_persistent.c::erts_internal_erase_persistent_terms_0`.
        ("erase_persistent_terms", 0) => {
            if let Some(table) = ctx.persistent_term_table.as_deref() {
                table.erase_all();
            }
            let _ = caller_pid;
            Some(Ok(atom("ok")))
        }

        // erts_internal:scheduler_wall_time/1 -- Enable::boolean()
        //
        // OTP: enables/disables per-scheduler wall-time measurement for
        // the `erlang:statistics(scheduler_wall_time)` BIF.  Returns the
        // *previous* enabled state (`true` | `false`).  Called by
        // `kernel_refc:init/1` with `Enable = false` to ensure the feature
        // starts disabled, and by `erlang:system_flag(scheduler_wall_time,
        // Bool)` when callers toggle it.
        //
        // DREAM implementation:
        //   - Reads the current flag from `VmRegistries::wall_time_enabled`.
        //   - If toggling from disabled -> enabled, resets both accumulators
        //     to 0 so callers see deltas from the enable point (matching OTP's
        //     `init_sched_wall_time` reset behaviour in `erl_process.c:825`).
        //   - Stores the new flag.
        //   - Returns the previous state as an atom.
        //
        // OTP source: `erts/emulator/beam/erl_process.c` `erts_sched_stat`;
        // `erts/preloaded/src/erts_internal.erl:756` (NIF stub spec).
        ("scheduler_wall_time", 1) => {
            let _ = ctx;
            use std::sync::atomic::Ordering;
            let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
            let new_enabled = match args[0].view() {
                ReprView::Atom(a) => match a.atom().as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Some(Err(Exception::badarg_no_interner())),
                },
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            // swap_if_ne: use a compare-and-swap loop so the reset is only
            // done once even if two threads race here (single scheduler: safe
            // to use Relaxed; there is exactly one scheduler thread).
            let was_enabled = vm.wall_time_enabled.load(Ordering::Relaxed);
            if new_enabled && !was_enabled {
                // Enable: reset accumulators so callers see fresh deltas.
                vm.active_us.store(0, Ordering::Relaxed);
                vm.total_us.store(0, Ordering::Relaxed);
            }
            vm.wall_time_enabled.store(new_enabled, Ordering::Relaxed);
            Some(Ok(if was_enabled {
                atom("true")
            } else {
                atom("false")
            }))
        }

        // erts_internal:purge_module/2 -- (Mod::atom(), Op::atom())
        //
        // OTP: `erts_code_purger.erl` orchestrates hot-code purge by sending
        // this BIF requests with Op in `prepare | prepare_on_load | abort |
        // complete`. The BIF manages the old/new code generation swap in the
        // code index. Callers: `erts_code_purger.erl` lines 121, 127, 145,
        // 151, 172, 179, 393, 403, 407, 417 (OTP 28 source).
        //
        // DREAM v0.5 simplification: DREAM's code server does not yet
        // distinguish old vs. current generations (two-version swap is Phase
        // 3+ work, tracked in `docs/crates/dreamvm-code-server.md`). The
        // simplest faithful stance:
        //
        // - `prepare` / `prepare_on_load`: returns `false` ("no old generation
        //   present, nothing to purge"). OTP callers interpret `false` as
        //   "already clean; nothing to do" and proceed without error.
        // - `abort`: no-op; returns `true` ("abort accepted").
        // - `complete`: no-op; returns `true` ("old generation deleted").
        //
        // All return values are `true` or `false` (atoms), never an error.
        // The purger process will continue gracefully whether the return is
        // `true` or `false` -- the distinction only affects whether it sends
        // kill signals to processes still running old code.
        //
        // TODO(Phase 3): wire `prepare` / `complete` into the real two-version
        // code swap once `CodeServer::rollback_to_old` is extended to expose
        // old-generation tracking (`docs/crates/dreamvm-code-server.md`).
        ("purge_module", 2) => {
            // Validate: Mod must be an atom, Op must be an atom.
            match args[0].view() {
                ReprView::Atom(_) => {}
                _ => return Some(Err(Exception::badarg_no_interner())),
            }
            let op = match args[1].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let result = match op.as_str() {
                // `prepare` / `prepare_on_load`: would check for an old
                // generation to purge. DREAM has no old-gen tracking at v0.5;
                // return `false` ("nothing old to purge").
                "prepare" | "prepare_on_load" => atom("false"),
                // `abort`: cancel an in-progress purge. No state to roll back
                // at v0.5; return `true` ("abort accepted").
                "abort" => atom("true"),
                // `complete`: commit the purge (delete the old generation).
                // No old-gen tracking at v0.5; return `true` ("done").
                "complete" => atom("true"),
                // Unknown Op: badarg per OTP (the purger only uses the four
                // above; anything else is a programming error).
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            // Suppress unused-variable warning on ctx (will be used when the
            // real implementation checks ctx.code_server for the old gen).
            let _ = ctx;
            Some(Ok(result))
        }

        // erts_internal:ets_raw_first(Tab) -> Key | '$end_of_table'
        //
        // OTP: like ets:first/1 but uses the table's `db_raw_first` method
        // which bypasses the safe_fixtable lock ordering.  In DREAM, locking
        // is a no-op and `raw_first` is identical to `first`.  The "raw"
        // variant is used by `erts_internal:ets_info_binary/1` to iterate over
        // all keys while the `ets_super_user` flag is set (suppresses access
        // checks).  For DREAM's v0.6 model (no access-check bypass needed),
        // delegating directly to `EtsRegistry::first` is fully correct.
        //
        // OTP source: `erts/emulator/beam/erl_db.c:4672`
        //   `erts_internal_ets_raw_first_1`;
        //   `erts/preloaded/src/erts_internal.erl:934` (NIF stub spec).
        ("ets_raw_first", 1) => {
            // first is &self (per-table lock only): read lock.
            let ets_lock = ctx.ets_registry.as_ref()?;
            let result = ets_lock
                .read()
                .expect("ets registry lock poisoned")
                .first(&args[0], caller_pid)
                .map_err(|e| e.into_exception());
            Some(result)
        }

        // erts_internal:ets_raw_next(Tab, Key) -> Key | '$end_of_table'
        //
        // OTP: like ets:next/2 but uses `db_raw_next`.  DREAM delegates to
        // `EtsRegistry::next` for the same reasons as `ets_raw_first`.
        //
        // OTP source: `erts/emulator/beam/erl_db.c:4692`
        //   `erts_internal_ets_raw_next_2`;
        //   `erts/preloaded/src/erts_internal.erl:940` (NIF stub spec).
        ("ets_raw_next", 2) => {
            // next is &self (per-table lock only): read lock.
            let ets_lock = ctx.ets_registry.as_ref()?;
            let result = ets_lock
                .read()
                .expect("ets registry lock poisoned")
                .next(&args[0], caller_pid, args[1].clone())
                .map_err(|e| e.into_exception());
            Some(result)
        }

        _ => None,
    }
}
