//! `erts_internal:*` BIF handlers requiring scheduler state.
//!
//! Called from `dispatch_runtime_bif` when `module_name == "erts_internal"`.
//! Returns `Some(result)` when the call is handled, `None` to fall through to
//! the BIF table.

use dreamvm_error::Exception;
use dreamvm_term::{Pid, ReprView, Term};

use crate::{ModuleActivationRetryOperation, ProcessBifCtx, RuntimeBifResult};
use dreamvm_code_server::{CallablePurgeToken, PrepareCallablePurge};

/// Dispatch `erts_internal:*` BIFs that require scheduler state.
///
/// Called from `dispatch_runtime_bif` when `module_name == "erts_internal"`.
/// Returns `Some(result)` when the call is handled, `None` to fall through.
pub(crate) fn dispatch_erts_internal_bif(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    caller_pid: &Pid,
    callable_purge_token: Option<&mut Option<CallablePurgeToken>>,
) -> Option<RuntimeBifResult> {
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
            Some(RuntimeBifResult::complete(Ok(atom("ok"))))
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
                    _ => {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    }
                },
                _ => {
                    return Some(RuntimeBifResult::complete(Err(
                        Exception::badarg_no_interner(),
                    )));
                }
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
            Some(RuntimeBifResult::complete(Ok(if was_enabled {
                atom("true")
            } else {
                atom("false")
            })))
        }

        // erts_internal:purge_module/2 (Mod::atom(), Op::atom())
        //
        // OTP: `erts_code_purger.erl` orchestrates hot-code purge by sending
        // this BIF requests with Op in `prepare | prepare_on_load | abort |
        // complete`. The BIF manages the old/new code generation swap in the
        // code index. Callers: `erts_code_purger.erl` lines 121, 127, 145,
        // 151, 172, 179, 393, 403, 407, 417 (OTP source).
        //
        // Like the C BIF (`erts/emulator/beam/beam_bif_load.c::
        // erts_internal_purge_module_2`), this is a process-local protocol.
        // `prepare` closes old-generation callable admission before code scans
        // begin and parks the exact move-only token on the calling process.
        // `abort` consumes that matching token, restores Old, wakes admission
        // retries, and returns `false`. `complete` consumes it, retires the
        // exact old generation, wakes retries, and returns `true`.
        // `prepare_on_load` returns `false` only when the module name is not
        // logically registered; a registered module without the rejected
        // candidate remains a protocol error and raises `badarg`.
        //
        // A duplicate prepare, a terminal operation without a token, or a
        // terminal operation naming another module raises `badarg`. A module
        // mismatch leaves the live token parked so the caller can still finish
        // the right attempt. DREAM's ordinary code purge uses the same
        // CodeServer protocol, but performs the process-code scan and any hard
        // victim handling before it consumes the token.
        //
        // All return values are `true` / `false` (atoms), or `badarg` for a
        // non-atom Mod/Op or an unknown Op.
        ("purge_module", 2) => {
            // Validate: Mod must be an atom, Op must be an atom.
            let module_name = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => {
                    return Some(RuntimeBifResult::complete(Err(
                        Exception::badarg_no_interner(),
                    )));
                }
            };
            let op = match args[1].view() {
                ReprView::Atom(a) => match parse_purge_op(a.atom().as_str()) {
                    Some(op) => op,
                    // Unknown Op: badarg per OTP (the purger only uses the four
                    // above; anything else is a programming error).
                    None => {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    }
                },
                _ => {
                    return Some(RuntimeBifResult::complete(Err(
                        Exception::badarg_no_interner(),
                    )));
                }
            };

            // Without a code server wired (no scheduler context), there is no
            // old-generation tracking reachable: report "nothing to purge".
            let Some(server_arc) = ctx.code_server.as_deref() else {
                return Some(RuntimeBifResult::complete(match op {
                    PurgeOp::Prepare | PurgeOp::PrepareOnLoad => Ok(atom("false")),
                    PurgeOp::Complete | PurgeOp::Abort => Err(Exception::badarg_no_interner()),
                }));
            };

            let Some(token_slot) = callable_purge_token else {
                return Some(RuntimeBifResult::complete(Err(
                    Exception::badarg_no_interner(),
                )));
            };
            let mut server = server_arc.lock().expect("code server lock poisoned");
            let result = match op {
                PurgeOp::Prepare | PurgeOp::PrepareOnLoad if token_slot.is_some() => {
                    return Some(RuntimeBifResult::complete(Err(
                        Exception::badarg_no_interner(),
                    )));
                }
                PurgeOp::Prepare => match server.prepare_old_callable_purge(&module_name) {
                    PrepareCallablePurge::Prepared(token) => {
                        *token_slot = Some(token);
                        true
                    }
                    PrepareCallablePurge::NoOldGeneration
                    | PrepareCallablePurge::AttemptIdentityExhausted => false,
                    PrepareCallablePurge::ActivationReserved(retry) => {
                        return Some(RuntimeBifResult::ActivationReserved {
                            retry,
                            operation: ModuleActivationRetryOperation::ErtsInternalPrepare {
                                failed_on_load: false,
                            },
                            module: module_name,
                        });
                    }
                    PrepareCallablePurge::AlreadyPending(_)
                    | PrepareCallablePurge::AlreadyKilling(_) => {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    }
                },
                PurgeOp::PrepareOnLoad => match server.prepare_failed_on_load_purge(&module_name) {
                    Ok(token) => {
                        *token_slot = Some(token);
                        true
                    }
                    Err(dreamvm_code_server::PrepareFailedOnLoadPurgeError::NoModule {
                        ..
                    }) => false,
                    Err(
                        dreamvm_code_server::PrepareFailedOnLoadPurgeError::ActivationReserved {
                            retry,
                            ..
                        },
                    ) => {
                        return Some(RuntimeBifResult::ActivationReserved {
                            retry,
                            operation: ModuleActivationRetryOperation::ErtsInternalPrepare {
                                failed_on_load: true,
                            },
                            module: module_name,
                        });
                    }
                    Err(_) => {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    }
                },
                PurgeOp::Complete => {
                    let Some(token) = token_slot.as_ref() else {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    };
                    if !token.matches_module(&module_name)
                        || server.validate_pending_callable_purge(token).is_err()
                    {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    }
                    let token = token_slot
                        .take()
                        .expect("validated direct purge token remains parked");
                    server.complete_old_callable_purge(token).is_ok()
                }
                PurgeOp::Abort => {
                    let Some(token) = token_slot.as_ref() else {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    };
                    if !token.matches_module(&module_name)
                        || server.validate_pending_callable_purge(token).is_err()
                    {
                        return Some(RuntimeBifResult::complete(Err(
                            Exception::badarg_no_interner(),
                        )));
                    }
                    let token = token_slot
                        .take()
                        .expect("validated direct purge token remains parked");
                    let _ = server.abort_old_callable_purge(token);
                    false
                }
            };
            Some(RuntimeBifResult::complete(Ok(atom(if result {
                "true"
            } else {
                "false"
            }))))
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
            Some(RuntimeBifResult::complete(result))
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
            Some(RuntimeBifResult::complete(result))
        }

        // erts_internal:notify_breakpoint_hit(MFA, Line, ResumeAction) ->
        //     ok | noproc | abort
        //
        // The NIF the pure-Erlang `erts_internal:breakpoint/4` body calls when a
        // process hits a line breakpoint. It routes the debugger event to the
        // registered debugger and tells the caller whether to suspend:
        //
        //   - caller IS the debugger        -> `abort` (never let the debugger
        //     deadlock on its own breakpoint; `breakpoint/4` then runs on
        //     without suspending)
        //   - no debugger registered        -> `noproc` (same: run on)
        //   - delivered to the debugger      -> `ok` (the caller then blocks in
        //     `receive ResumeRef`, i.e. suspends until the debugger fires the
        //     resume closure)
        //
        // Lives here rather than as a `#[bif]` because it must reach the process
        // table to deliver `{debugger_event, Session, {breakpoint, Pid, MFA,
        // Line, ResumeAction}}` into the debugger's mailbox and wake it.
        //
        // OTP source: `erts/emulator/beam/erl_debugger.c`
        //   `erts_internal_notify_breakpoint_hit_3` + `erts_send_debugger_event`;
        //   `erts/preloaded/src/erts_internal.erl` `breakpoint/4` (the caller).
        ("notify_breakpoint_hit", 3) => {
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                unreachable!(
                    "selected runtime dispatch claims debugger delivery before raw-term decoding"
                )
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let caller_identity = caller_pid
                    .local_parts(ctx.services.identity_domain())
                    .map(|_| caller_pid.clone());
                match dreamvm_bif_erlang::debugger::registered() {
                    Some((debugger_pid, _))
                        if caller_identity
                            .as_ref()
                            .is_some_and(|caller| caller == &debugger_pid) =>
                    {
                        // The debugger hit its own breakpoint: abort, do not suspend.
                        Some(RuntimeBifResult::complete(Ok(atom("abort"))))
                    }
                    Some((debugger_pid, session)) if caller_identity.is_some() => {
                        let event = Term::tuple(vec![
                            atom("breakpoint"),
                            Term::pid(caller_identity.expect("guarded above")),
                            args[0].clone(), // {Module, Function, Arity}
                            args[1].clone(), // Line
                            args[2].clone(), // ResumeAction closure
                        ]);
                        let envelope = Term::tuple(vec![
                            atom("debugger_event"),
                            Term::int(session as i64),
                            event,
                        ]);
                        let Some(_) = debugger_pid.local_parts(ctx.services.identity_domain())
                        else {
                            return Some(RuntimeBifResult::complete(Ok(atom("noproc"))));
                        };
                        if ctx.resident_ops.send(&debugger_pid, envelope) {
                            ctx.wakeups.push(crate::Wake::plain(debugger_pid));
                            Some(RuntimeBifResult::complete(Ok(atom("ok"))))
                        } else {
                            // Debugger vanished between lookup and delivery.
                            Some(RuntimeBifResult::complete(Ok(atom("noproc"))))
                        }
                    }
                    Some(_) => Some(RuntimeBifResult::complete(Ok(atom("noproc")))),
                    None => Some(RuntimeBifResult::complete(Ok(atom("noproc")))),
                }
            }
        }

        _ => None,
    }
}

/// The four `erts_internal:purge_module/2` operations.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl::purge_module/2` spec
/// (`Op :: 'prepare' | 'prepare_on_load' | 'abort' | 'complete'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PurgeOp {
    /// `prepare`: probe for an ordinary old generation to purge.
    Prepare,
    /// `prepare_on_load`: move the exact rejected pending candidate into the
    /// saved-old purge lane and claim its hard-purge token.
    PrepareOnLoad,
    /// `complete`: free the old generation.
    Complete,
    /// `abort`: cancel a soft-purge; leave the old generation in place.
    Abort,
}

/// Parse the `Op` atom of `erts_internal:purge_module/2`.
///
/// Returns `None` for any atom outside the OTP-defined set (`badarg`).
fn parse_purge_op(op: &str) -> Option<PurgeOp> {
    match op {
        "prepare" => Some(PurgeOp::Prepare),
        "prepare_on_load" => Some(PurgeOp::PrepareOnLoad),
        "complete" => Some(PurgeOp::Complete),
        "abort" => Some(PurgeOp::Abort),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // purge_module/2 Op parsing -- the badarg boundary (OTP contract)
    // -----------------------------------------------------------------------

    #[test]
    fn parse_purge_op_maps_the_four_otp_ops() {
        assert_eq!(parse_purge_op("prepare"), Some(PurgeOp::Prepare));
        assert_eq!(
            parse_purge_op("prepare_on_load"),
            Some(PurgeOp::PrepareOnLoad)
        );
        assert_eq!(parse_purge_op("complete"), Some(PurgeOp::Complete));
        assert_eq!(parse_purge_op("abort"), Some(PurgeOp::Abort));
    }

    #[test]
    fn parse_purge_op_rejects_unknown_op_as_badarg() {
        // OTP raises BADARG for any Op outside the defined set; `None` is the
        // signal the dispatch arm turns into `Exception::badarg`.
        assert_eq!(parse_purge_op("frobnicate"), None);
        assert_eq!(parse_purge_op(""), None);
        assert_eq!(parse_purge_op("Prepare"), None);
    }
}
