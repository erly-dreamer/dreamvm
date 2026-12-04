//! `CoverSession` and `ClusterCoverSession` runtime.

use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime};

use crate::anchor::{Anchor, AnchorError, CleanupAction, CompanionError};
use crate::deps::erly_erldist::{Adapter, DistMessage};
use crate::deps::erly_rpc::{PendingId, Rpc, Status, take_badrpc_reason};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::cover::blocking::error::CoverClientError;
use crate::cover::blocking::form_patch::{
    FormPatchModuleState, fp_instrument_modules, fp_reset, fp_snapshot, fp_uncover_all,
    fp_uncover_fire_and_forget,
};
use crate::cover::blocking::native::{
    args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
    args_set_coverage_mode_none, is_instrumentation_invariant_skip, is_stdlib_module,
    parse_coverage_support, parse_get_coverage, parse_loaded_modules, parse_reset_coverage,
    parse_set_coverage_mode,
};
use crate::cover::blocking::path::resolve_path;
use crate::cover::blocking::types::{
    AnchorPolicy, CoverConfig, CoverPath, CoverageMode, CoverageSnapshot, ModuleFilter,
};

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build the anchor's cleanup-action list for a freshly instrumented session.
///
/// The two coverage paths have different teardowns, and the registered
/// actions have to match the path that actually ran:
///
/// - [`CoverPath::FormPatch`] instruments per module, so every instrumented
///   module gets its own [`CleanupAction::CoverUncover`] carrying the owner
///   reference the companion returned for it. The owners come from the
///   per-module state rather than the module filter: only modules the
///   companion actually instrumented have anything to revert.
/// - [`CoverPath::Native`] is node-global `code:set_coverage_mode/1`, which
///   only affects code loaded after the call. One
///   [`CleanupAction::SetCoverageModeNone`] resets that default so
///   subsequent loads are uninstrumented; already-loaded instrumented
///   modules are not visited, and no module list is involved.
pub(crate) fn cleanup_actions_for(
    resolved_path: CoverPath,
    form_patch_states: &[FormPatchModuleState],
) -> Vec<CleanupAction> {
    match resolved_path {
        CoverPath::FormPatch => form_patch_states
            .iter()
            .map(|s| CleanupAction::CoverUncover {
                module: s.module.clone(),
                owner: s.owner.clone(),
            })
            .collect(),
        CoverPath::Native => vec![CleanupAction::SetCoverageModeNone],
        CoverPath::Auto => unreachable!("resolve_path must not return CoverPath::Auto"),
    }
}

fn send_msg<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pending_id: PendingId,
    msg: DistMessage,
) -> Result<(), CoverClientError> {
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry and its alias-index
        // entry; a rejected send would leave them awaiting in the
        // caller-owned `Rpc` after this function returns. Cancel, matching the
        // retirement discipline of the anchor module and the pipeline send
        // path, so the correlation is gone before the error surfaces.
        rpc.cancel(pending_id);
        return Err(CoverClientError::Adapter {
            source: Box::new(e),
        });
    }
    Ok(())
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
    context: &'static str,
) -> Result<Term, CoverClientError> {
    match rpc.poll(pending_id) {
        Status::Ready(reply) => return Ok(reply),
        // Locally observed channel close: no reply term was received, so
        // this is distinct from a malformed reply (`UnexpectedReply`).
        Status::Unknown => {
            return Err(CoverClientError::NodeDown { context });
        }
        Status::Pending => {}
    }
    crate::deps::erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        crate::deps::erly_rpc_blocking::DriveError::Timeout => {
            CoverClientError::Timeout { context }
        }
        crate::deps::erly_rpc_blocking::DriveError::NodeDown => {
            CoverClientError::NodeDown { context }
        }
        crate::deps::erly_rpc_blocking::DriveError::Adapter(e) => CoverClientError::Adapter {
            source: Box::new(e),
        },
    })
}

/// Bound the pending-call state retained while removing per-module
/// round-trip serialization. This matches the tokio sibling's window.
const MAX_IN_FLIGHT_MODULE_RPCS: usize = 64;

pub(crate) struct ModuleRpcSpec {
    module: Atom,
    function: Atom,
    context: &'static str,
}

impl ModuleRpcSpec {
    pub(crate) fn code(function: &'static str, context: &'static str) -> Self {
        Self {
            module: Atom::known("code"),
            function: Atom::known(function),
            context,
        }
    }
}

/// Issue independent module RPCs in bounded batches, then consume their
/// replies in module order.
///
/// Any unconsumed calls in the current batch are cancelled before an error is
/// returned, so pipelining does not leave pending state in the caller's
/// reusable [`Rpc`].
pub(crate) fn pipeline_module_rpcs<A, MakeArgs, HandleReply>(
    rpc: &mut Rpc,
    adapter: &mut A,
    modules: &[Atom],
    request: ModuleRpcSpec,
    timeout: Duration,
    make_args: MakeArgs,
    mut handle_reply: HandleReply,
) -> Result<(), CoverClientError>
where
    A: Adapter,
    MakeArgs: Fn(&Atom) -> Term,
    HandleReply: FnMut(&Atom, Term) -> Result<(), CoverClientError>,
{
    for batch in modules.chunks(MAX_IN_FLIGHT_MODULE_RPCS) {
        let mut pending = Vec::with_capacity(batch.len());
        for module in batch {
            let (pending_id, msg) = rpc.call(
                request.module.clone(),
                request.function.clone(),
                make_args(module),
            );
            if let Err(error) = send_msg(rpc, adapter, pending_id, msg) {
                for (_, pending_id) in pending {
                    rpc.cancel(pending_id);
                }
                return Err(error);
            }
            pending.push((module, pending_id));
        }

        let mut pending = pending.into_iter();
        while let Some((module, pending_id)) = pending.next() {
            let result = drive_pending(adapter, rpc, pending_id, timeout, request.context)
                .and_then(|reply| handle_reply(module, reply));
            if let Err(error) = result {
                rpc.cancel(pending_id);
                for (_, pending_id) in pending {
                    rpc.cancel(pending_id);
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Map an [`AnchorError`] from an anchor-policy install onto the cover
/// error family.
///
/// Called by both [`AnchorPolicy::RequireAnchor`] and
/// [`AnchorPolicy::OptionalAnchor`] installs in the single-peer and
/// cluster session families. Install failures (companion absent or
/// incompatible, incomplete RPC, timeout, orphaned install, badrpc
/// envelope, cleanup window too short) collapse into
/// [`CoverClientError::AnchorRequired`] with a static `reason` naming
/// which install cause fired; the typed cause stays reachable through
/// the direct [`crate::anchor::Anchor`] API. Transport errors surface
/// as [`CoverClientError::Adapter`], and `SpawnNotNegotiated`,
/// `UnexpectedReply`, and `ActionCountOverflow` pass through unchanged.
pub(crate) fn anchor_err_to_cover<E: std::error::Error + Send + Sync + 'static>(
    e: AnchorError<E>,
) -> CoverClientError {
    match e {
        // Cleanup outcomes keep their typed shape: a teardown the peer
        // reported as failed (or still running) is not an install failure.
        AnchorError::Companion(CompanionError::CleanupFailed { failures }) => {
            CoverClientError::CleanupFailed { failures }
        }
        AnchorError::Companion(CompanionError::CleanupTimeoutStillRunning { elapsed }) => {
            CoverClientError::CleanupTimeoutStillRunning { elapsed }
        }
        AnchorError::Companion(_) => CoverClientError::AnchorRequired {
            reason: "companion library not available or incompatible; anchor install failed",
        },
        AnchorError::Adapter(inner) => CoverClientError::Adapter {
            source: Box::new(inner),
        },
        AnchorError::SpawnNotNegotiated(s) => CoverClientError::SpawnNotNegotiated(s),
        AnchorError::Rpc(_) => CoverClientError::AnchorRequired {
            reason: "anchor RPC did not complete (badrpc or node-not-connected)",
        },
        AnchorError::Timeout { .. } => CoverClientError::AnchorRequired {
            reason: "anchor RPC timed out waiting for companion reply",
        },
        AnchorError::UnexpectedReply { context, term } => {
            CoverClientError::UnexpectedReply { context, term }
        }
        AnchorError::OrphanedInstall { .. } => CoverClientError::AnchorRequired {
            reason: "anchor install orphaned: peer may have started cleanup",
        },
        AnchorError::BadRpc { .. } => CoverClientError::AnchorRequired {
            reason: "anchor RPC returned {badrpc, _} envelope (nodedown, undef, system_limit, ...)",
        },
        AnchorError::CleanupTimeoutTooShort { .. } => CoverClientError::AnchorRequired {
            reason: "cleanup_now timeout shorter than companion reply window for action count",
        },
        AnchorError::ActionCountOverflow(overflow) => {
            CoverClientError::ActionCountOverflow(overflow)
        }
    }
}

/// Query `erlang:loaded/0` to get all loaded module atoms.
fn query_loaded_modules<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<Atom>, CoverClientError> {
    let (pending_id, msg) = rpc.call(Atom::known("erlang"), Atom::known("loaded"), Term::Nil);
    send_msg(rpc, adapter, pending_id, msg)?;
    let reply = drive_pending(adapter, rpc, pending_id, timeout, "erlang:loaded/0")?;
    parse_loaded_modules(reply)
}

/// Resolve `ModuleFilter` against the loaded module set.
fn resolve_module_filter(filter: &ModuleFilter, loaded: &[Atom]) -> Vec<Atom> {
    match filter {
        ModuleFilter::All => loaded
            .iter()
            .filter(|m| !is_stdlib_module(m)) // already excludes cover_* prefix
            .cloned()
            .collect(),
        ModuleFilter::Include(modules) => modules
            .iter()
            .filter(|m| !is_instrumentation_invariant_skip(m))
            .cloned()
            .collect(),
        ModuleFilter::Exclude(excluded) => {
            let excluded: HashSet<&Atom> = excluded.iter().collect();
            loaded
                .iter()
                .filter(|m| !excluded.contains(m) && !is_instrumentation_invariant_skip(m))
                .cloned()
                .collect()
        }
    }
}

/// Build the `args` term for `erly_companion:cleanup_anchor/2`.
///
/// Used by `CoverSession::end` (and `Drop`) to reconstruct the cleanup_now
/// RPC from the stashed `(anchor_pid, action_count)`. Stashing only the pid
/// and count (rather than the `Anchor` handle) keeps the anchor and session
/// lifetimes decoupled while still allowing a cleanup_now call with the scaled
/// reply timeout.
fn args_cleanup_anchor_term(pid: &Pid, action_count: usize) -> Result<Term, CoverClientError> {
    crate::anchor::args_cleanup_anchor(pid, action_count).map_err(CoverClientError::from)
}

/// Decode the `cleanup_anchor/2` reply through the anchor module's
/// decoder, lifting the typed cleanup outcomes into the cover error type.
/// `ok` succeeds; `{error, {action_failures, Fs}}` and `{error, timeout}`
/// keep their typed dispositions; any other shape is `UnexpectedReply`
/// with the offending term.
fn decode_cleanup_now_reply(reply: Term, elapsed: Duration) -> Result<(), CoverClientError> {
    crate::anchor::_decoding::decode_cleanup_anchor::<std::io::Error>(reply, elapsed)
        .map_err(map_cleanup_anchor_error)
}

/// Map the anchor decoder's cleanup outcomes into the cover error type,
/// keeping cleanup diagnostics specific to cleanup: the typed failure and
/// timeout dispositions survive, and a companion `{error, Reason}` (such
/// as `noproc`) names the cleanup operation and preserves the original
/// reason instead of surfacing through the install-failure mapping.
pub(crate) fn map_cleanup_anchor_error(e: AnchorError<std::io::Error>) -> CoverClientError {
    match e {
        AnchorError::Companion(CompanionError::CleanupFailed { failures }) => {
            CoverClientError::CleanupFailed { failures }
        }
        AnchorError::Companion(CompanionError::CleanupTimeoutStillRunning { elapsed }) => {
            CoverClientError::CleanupTimeoutStillRunning { elapsed }
        }
        AnchorError::Companion(CompanionError::PeerError { reason }) => {
            CoverClientError::AnchorOperationFailed {
                call: "erly_companion:cleanup_anchor/2",
                reason: Box::new(reason),
            }
        }
        other => anchor_err_to_cover(other),
    }
}

/// Probe whether the peer's `erly_companion` supports the form-patch path.
///
/// Uses `erlang:function_exported(erly_companion, cover_instrument, 5)`:
/// returns `true` when the module is loaded and exports the function.
/// `false` answers "no such export" without distinguishing the two
/// causes -- the module not being loaded, or a loaded module that lacks
/// the export -- so `CompanionRequired` describes the capability as
/// unavailable rather than claiming one cause. Any other success shape
/// surfaces `UnexpectedReply`; `{badrpc, _}` envelopes surface `BadRpc`
/// separately.
///
/// Called before instrumentation when `companion_required_for_form_patch` is
/// `true` so that we fail fast with a typed error rather than letting the
/// first `cover_instrument` RPC fail with a confusing `badrpc` / nofile.
pub(crate) fn probe_companion_present<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let args = Term::List {
        elements: vec![
            Term::Atom(Atom::known("erly_companion")),
            Term::Atom(Atom::known("cover_instrument")),
            Term::Integer(5),
        ],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("function_exported"),
        args,
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let mut reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erlang:function_exported/3",
    )?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "erlang:function_exported/3",
            reason: Box::new(reason),
        });
    }
    match &reply {
        // `true`: the module is loaded and exports the form-patch entry.
        Term::Atom(a) if a.as_str() == "true" => Ok(()),
        // `false`: `erlang:function_exported/3` found no such export. This
        // covers both causes -- the module is not loaded, or it is loaded
        // without the export (a companion too old for form-patch) -- and
        // the probe cannot tell them apart, so the reason describes the
        // capability as unavailable instead of claiming either.
        Term::Atom(a) if a.as_str() == "false" => Err(CoverClientError::CompanionRequired {
            reason: "erly_companion:cover_instrument/5 is not available on peer (module not \
                     loaded, or loaded without form-patch support; use RequireAnchor to load \
                     a current companion)",
        }),
        // Any other success payload is a malformed reply, not absence.
        _ => Err(CoverClientError::UnexpectedReply {
            context: "erlang:function_exported/3",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// CoverSession
// ---------------------------------------------------------------------------

/// Output of the post-anchor-install setup phase in `CoverSession::begin`.
type AfterAnchorOut = (Vec<Atom>, Vec<FormPatchModuleState>, Option<(Pid, usize)>);

/// A live coverage session attached to a single BEAM peer.
///
/// Owns borrowed `Rpc` and `Adapter` for its lifetime. Instrumentation is
/// installed on `begin()`; cleanup runs on `end()` or, best-effort, on `Drop`
/// if `end()` was not called.
///
/// The session borrows the caller's `Rpc` and `Adapter`; the caller retains
/// ownership and reuses them after `end()` completes.
pub struct CoverSession<'a, A: Adapter> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
    /// The resolved instrumentation path (never `Auto`).
    resolved_path: CoverPath,
    /// Coverage mode in effect.
    mode: CoverageMode,
    /// Modules the session drives coverage RPCs against; used for cleanup.
    ///
    /// On the native path this is the filtered loaded inventory recorded at
    /// begin time (a survey roster: `code:set_coverage_mode/1` only sets the
    /// future-load default, so a member loaded before the mode was set is
    /// instrumented once reloaded). The peer reports coverage for a member
    /// only when its loaded code supports the requested level, raising
    /// `badarg` otherwise. On the form-patch path each member was compiled
    /// and loaded by `fp_instrument_modules`.
    instrumented: Vec<Atom>,
    /// Per-module state for the form-patch path. Empty on the native path.
    form_patch_states: Vec<FormPatchModuleState>,
    /// Stashed anchor pid and registered action count for `end()` cleanup
    /// (see module-level anchor composition note). `None` when
    /// `AnchorPolicy::NoAnchor` or when the session already ended.
    /// The action count is required by `cleanup_anchor/2` to compute a
    /// scaled reply timeout.
    anchor_pid: Option<(Pid, usize)>,
    /// Whether `end()` has been called; suppresses best-effort `Drop` cleanup.
    ended: bool,
}

impl<'a, A: Adapter> CoverSession<'a, A> {
    /// Begin a single-peer coverage session.
    ///
    /// Probes `code:coverage_support()` to resolve `Auto` or explicit
    /// `Native`; skips that probe for explicit `FormPatch`; installs the
    /// anchor per `AnchorPolicy`; instruments the filtered module set via the
    /// resolved path.
    ///
    /// # Anchor composition
    ///
    /// `Anchor::install` borrows `rpc` and `adapter` for the lifetime of the
    /// returned handle. The session needs those borrows too. We resolve this by
    /// installing the anchor inside `begin`, stashing only the `anchor_pid`
    /// (not the handle), then dropping the `Anchor` handle. Dropping the
    /// handle only releases the local borrow: its `Drop` issues no RPC, and
    /// the peer-side anchor process monitors the node connection
    /// independently. The session keeps the stashed pid and issues the
    /// cleanup_now itself on `end()` (and best-effort on `Drop`).
    ///
    /// # Partial-failure cleanup
    ///
    /// If any step after anchor installation fails, `begin` attempts a
    /// best-effort `cleanup_anchor_now` before returning the original error.
    /// This prevents leaking the remote anchor process when `Self` is never
    /// constructed and `Drop` therefore never runs. Form-patch partial
    /// instrumentation cleanup is handled inside `begin_after_anchor`.
    ///
    /// # Form-patch errors
    ///
    /// - [`CoverClientError::AlreadyCovered`]: another session covers a
    ///   module in the filter on this peer.
    /// - [`CoverClientError::LoadedCodeDiffers`]: a module's loaded code
    ///   differs from its object file on the peer's code path, which the
    ///   session would restore at the end.
    /// - [`CoverClientError::InstrumentationUncertain`]: without an anchor,
    ///   the connection failed while a module was being instrumented, so the
    ///   peer may be running the instrumented module. Nothing is rolled back
    ///   for it. With an anchor, the anchor holds that module's teardown and
    ///   `begin` runs it before returning the transport error.
    // erly-no-badrpc-check: the match arms here are on config.anchor_policy
    // (an enum) and begin_after_anchor's Result, not on a raw RPC reply Term.
    // When the coverage-support probe is needed, its reply is immediately
    // passed to parse_coverage_support, which handles the badrpc shape.
    pub fn begin(
        rpc: &'a mut Rpc,
        adapter: &'a mut A,
        config: CoverConfig,
        timeout: Duration,
    ) -> Result<Self, CoverClientError> {
        let resolved_path = if config.path == CoverPath::FormPatch {
            CoverPath::FormPatch
        } else {
            let coverage_support = {
                let (pending_id, msg) = rpc.call(
                    Atom::known("code"),
                    Atom::known("coverage_support"),
                    args_coverage_support(),
                );
                send_msg(rpc, adapter, pending_id, msg)?;
                let reply =
                    drive_pending(adapter, rpc, pending_id, timeout, "code:coverage_support/0")?;
                parse_coverage_support(reply)?
            };
            resolve_path(config.path, coverage_support, config.mode)?
        };

        // Derive our local NodeName from the Rpc's synthesised self_pid node
        // atom. The self_pid node atom is set at Rpc::new time from the
        // LocalCaller's node name; NodeName::parse round-trips cleanly.
        let local_node: NodeName = {
            let node_atom = rpc.self_pid().node();
            NodeName::parse(node_atom.as_str()).unwrap_or_else(|_| {
                NodeName::parse("erly@127.0.0.1").expect("fallback node name is valid")
            })
        };

        // Anchor installation: install and stash only the pid, then drop the
        // Anchor handle (its Drop does not issue an RPC).
        let mut anchor_pid: Option<(Pid, usize)> = match config.anchor_policy {
            AnchorPolicy::RequireAnchor => {
                let anchor = Anchor::install(rpc, adapter, local_node, vec![], timeout)
                    .map_err(anchor_err_to_cover)?;
                let pid = anchor.anchor_pid().clone();
                // Drop the Anchor handle. Its Drop issues no RPC;
                // our stashed (pid, action_count) takes over the cleanup_now
                // responsibility. Action count starts at 0 (install with vec![]).
                drop(anchor);
                Some((pid, 0))
            }
            AnchorPolicy::OptionalAnchor => {
                // Try to install; skip on companion absence.
                match Anchor::install(rpc, adapter, local_node, vec![], timeout) {
                    Ok(anchor) => {
                        let pid = anchor.anchor_pid().clone();
                        drop(anchor);
                        Some((pid, 0))
                    }
                    Err(AnchorError::Companion(_)) => None,
                    Err(e) => return Err(anchor_err_to_cover(e)),
                }
            }
            AnchorPolicy::NoAnchor => None,
        };

        // Steps 4-7: post-anchor setup. If any of these fail, we perform
        // best-effort anchor cleanup before returning the error.
        match Self::begin_after_anchor(
            rpc,
            adapter,
            &config,
            resolved_path,
            &mut anchor_pid,
            timeout,
        ) {
            Ok((modules, form_patch_states, final_anchor_pid)) => Ok(Self {
                rpc,
                adapter,
                resolved_path,
                mode: config.mode,
                instrumented: modules,
                form_patch_states,
                anchor_pid: final_anchor_pid,
                ended: false,
            }),
            Err(setup_err) => {
                // Best-effort cleanup: undo the anchor. The reply is ignored;
                // the peer-side anchor will also clean up on nodedown if this
                // call does not reach it. Unguarded dispatch: a skipped call
                // here would leave the lease alive with no local record and
                // no Drop fallback to follow.
                if let Some((ref pid, action_count)) = anchor_pid {
                    let _ = dispatch_cleanup_anchor(rpc, adapter, pid, action_count, timeout);
                }
                Err(setup_err)
            }
        }
    }

    /// Run the post-anchor-install steps of `begin`.
    ///
    /// Covers steps 4-7:
    ///   4. Query loaded modules.
    ///   5. Probe companion presence (FormPatch + companion_required only).
    ///   6. Instrument modules (native: set_coverage_mode; FormPatch: cover_instrument per module).
    ///   7. Update anchor actions.
    ///
    /// On error, any partially-instrumented form-patch modules are uncovered
    /// (best-effort) before the error is returned, so the caller's anchor
    /// cleanup is sufficient to undo all remote state.
    ///
    /// Returns `(modules, form_patch_states, final_anchor_pid)` on success.
    fn begin_after_anchor(
        rpc: &mut Rpc,
        adapter: &mut A,
        config: &CoverConfig,
        resolved_path: CoverPath,
        anchor_pid: &mut Option<(Pid, usize)>,
        timeout: Duration,
    ) -> Result<AfterAnchorOut, CoverClientError> {
        // Step 4: Resolve the module filter.
        let loaded = query_loaded_modules(rpc, adapter, timeout)?;
        let modules = resolve_module_filter(&config.module_filter, &loaded);

        // Step 5: When resolved_path is FormPatch and companion_required_for_form_patch is set,
        // probe companion presence BEFORE attempting instrumentation.  The probe runs after
        // anchor install so that RequireAnchor (which loads the companion) has already fired;
        // in that case the probe passes.  For NoAnchor/OptionalAnchor-without-companion the
        // probe catches absence here and returns CompanionRequired before any partial work.
        if resolved_path == CoverPath::FormPatch && config.companion_required_for_form_patch {
            probe_companion_present(rpc, adapter, timeout)?;
        }

        // Step 6: Instrument per the resolved path.
        let form_patch_states = match resolved_path {
            CoverPath::Native => {
                native_set_coverage_mode(rpc, adapter, config.mode, timeout)?;
                vec![]
            }
            CoverPath::FormPatch => {
                let anchor_clone = anchor_pid.as_ref().map(|(pid, _)| pid.clone());
                let mut attempted = 0usize;
                let res = fp_instrument_modules(
                    rpc,
                    adapter,
                    &modules,
                    config.mode,
                    anchor_clone.as_ref(),
                    &mut attempted,
                    timeout,
                );
                if let Some((_, count)) = anchor_pid.as_mut() {
                    *count = (*count).saturating_add(attempted);
                }
                match res {
                    Ok(states) => states,
                    Err((acknowledged, instrument_err)) => {
                        // Some modules were instrumented before the failure.
                        // Best-effort uncover so we don't leak counter arrays on
                        // the peer. The reply is ignored; errors here are secondary
                        // to the original instrument_err.
                        let _ = fp_uncover_all(rpc, adapter, &acknowledged, timeout);
                        return Err(instrument_err);
                    }
                }
            }
            CoverPath::Auto => {
                // resolve_path never returns Auto.
                unreachable!("resolve_path must not return CoverPath::Auto");
            }
        };

        // Step 7: Update the anchor with the actual CleanupActions for the
        // resolved path (see `cleanup_actions_for`). If we stashed a pid, we
        // update via erly_companion:update_anchor/2.
        let final_anchor_pid = if let Some((pid, count)) = anchor_pid.as_mut() {
            let actions = cleanup_actions_for(resolved_path, &form_patch_states);
            let new_count = actions.len();
            *count = (*count).max(new_count);
            if let Err(update_err) = update_anchor_actions(rpc, adapter, pid, actions, timeout) {
                // The update may not have reached the peer, so the anchor's
                // registered recipe cannot be relied on for rollback. Undo
                // the instrumentation this session just applied directly,
                // best-effort, before returning; `begin`'s error branch then
                // also terminates the anchor with whatever action list the
                // peer actually holds.
                match resolved_path {
                    CoverPath::Native => {
                        let _ = native_set_coverage_mode_none(rpc, adapter, timeout);
                    }
                    CoverPath::FormPatch => {
                        let _ = fp_uncover_all(rpc, adapter, &form_patch_states, timeout);
                    }
                    CoverPath::Auto => {
                        unreachable!("resolve_path must not return CoverPath::Auto")
                    }
                }
                return Err(update_err);
            }
            Some((pid.clone(), new_count))
        } else {
            None
        };

        Ok((modules, form_patch_states, final_anchor_pid))
    }

    /// Snapshot the current counters without resetting.
    pub fn snapshot(&mut self, timeout: Duration) -> Result<CoverageSnapshot, CoverClientError> {
        match self.resolved_path {
            CoverPath::Native => native_snapshot(
                self.rpc,
                self.adapter,
                self.mode,
                &self.instrumented,
                timeout,
            ),
            CoverPath::FormPatch => fp_snapshot(
                self.rpc,
                self.adapter,
                &self.form_patch_states,
                self.mode,
                timeout,
            ),
            CoverPath::Auto => unreachable!("resolved_path is never Auto"),
        }
    }

    /// Zero the counters in place.
    ///
    /// On the form-patch path, reset reloads each module's instrumented
    /// source with a fresh counter array. `counters` has no bulk-zero API;
    /// reloading is the simplest correct choice (the source is pre-printed
    /// in the module state; the companion recompiles and reloads with fresh
    /// counters at zero). It fails for a module this session no longer owns.
    pub fn reset(&mut self, timeout: Duration) -> Result<(), CoverClientError> {
        match self.resolved_path {
            CoverPath::Native => native_reset(self.rpc, self.adapter, &self.instrumented, timeout),
            CoverPath::FormPatch => {
                fp_reset(self.rpc, self.adapter, &self.form_patch_states, timeout)
            }
            CoverPath::Auto => unreachable!("resolved_path is never Auto"),
        }
    }

    /// Snapshot + reset in one logical operation. Each phase pipelines a
    /// bounded number of per-module RPCs; the snapshot phase completes before
    /// reset begins, so the operation is not atomic across the module set.
    ///
    /// The native reset targets exactly the modules the snapshot reported:
    /// `code:reset_coverage/1` raises `badarg` for a module not covered on
    /// the peer (`lib/kernel/src/code.erl` reset contract), so replaying the
    /// full pre-instrumentation inventory (which the snapshot phase may
    /// have narrowed by skipping `NotCovered` modules) would fail on
    /// entries the peer never covered.
    pub fn snapshot_and_reset(
        &mut self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError> {
        match self.resolved_path {
            CoverPath::Native => {
                let snap = native_snapshot(
                    self.rpc,
                    self.adapter,
                    self.mode,
                    &self.instrumented,
                    timeout,
                )?;
                let snap_modules: Vec<Atom> =
                    snap.modules.iter().map(|m| m.module.clone()).collect();
                native_reset(self.rpc, self.adapter, &snap_modules, timeout)?;
                Ok(snap)
            }
            CoverPath::FormPatch => {
                let snap = fp_snapshot(
                    self.rpc,
                    self.adapter,
                    &self.form_patch_states,
                    self.mode,
                    timeout,
                )?;
                fp_reset(self.rpc, self.adapter, &self.form_patch_states, timeout)?;
                Ok(snap)
            }
            CoverPath::Auto => unreachable!("resolved_path is never Auto"),
        }
    }

    /// End the session: take a final snapshot, run cleanup, return the
    /// snapshot.
    ///
    /// When an anchor is registered, its recipe is the one authoritative
    /// teardown: `cleanup_anchor_now` runs the registered reset/uncover
    /// actions synchronously and the reply confirms them. `timeout` must
    /// be at least [`min_cleanup_timeout`](crate::anchor::min_cleanup_timeout)
    /// `(action_count)`: the companion's reply window scales with the
    /// registered action count, and a shorter timeout is rejected with a
    /// typed error before the synchronous cleanup is dispatched. The
    /// final snapshot RPCs still run, and the armed `Drop` fallback still
    /// sends the fire-and-forget cleanup after the error. Without an
    /// anchor, the direct teardown runs instead. The `ended` flag is set
    /// only after the full teardown succeeds, so an error return leaves
    /// the `Drop` fallback armed: the fire-and-forget anchor cleanup then
    /// still runs for whatever the explicit path did not reach.
    pub fn end(mut self, timeout: Duration) -> Result<CoverageSnapshot, CoverClientError> {
        let snap = match (self.resolved_path, self.anchor_pid.is_some()) {
            (CoverPath::Native, true) => native_snapshot(
                self.rpc,
                self.adapter,
                self.mode,
                &self.instrumented,
                timeout,
            )?,
            (CoverPath::Native, false) => {
                let snap = native_snapshot(
                    self.rpc,
                    self.adapter,
                    self.mode,
                    &self.instrumented,
                    timeout,
                )?;
                // Reset the peer's default coverage mode so subsequent code
                // loads are not instrumented (already-loaded instrumented
                // modules keep their counters). Scope doc: native-path
                // cleanup is "stopping coverage mode on the peer is
                // sufficient." Mirrors `erly_inspect::cover::tokio::CoverTokioClient::end`.
                native_set_coverage_mode_none(self.rpc, self.adapter, timeout)?;
                snap
            }
            (CoverPath::FormPatch, true) => fp_snapshot(
                self.rpc,
                self.adapter,
                &self.form_patch_states,
                self.mode,
                timeout,
            )?,
            (CoverPath::FormPatch, false) => {
                let snap = fp_snapshot(
                    self.rpc,
                    self.adapter,
                    &self.form_patch_states,
                    self.mode,
                    timeout,
                )?;
                // Uncover all modules (best-effort: first error is returned).
                fp_uncover_all(self.rpc, self.adapter, &self.form_patch_states, timeout)?;
                snap
            }
            (CoverPath::Auto, _) => unreachable!("resolved_path is never Auto"),
        };

        // Anchored sessions tear down through the registered recipe; the
        // synchronous reply confirms the actions completed. Without an
        // anchor there is nothing further to run.
        if let Some((ref pid, action_count)) = self.anchor_pid {
            cleanup_anchor_now(self.rpc, self.adapter, pid, action_count, timeout)?;
        }

        // Teardown fully resolved: suppress the `Drop` fallback.
        self.ended = true;
        Ok(snap)
    }

    /// The resolved instrumentation path.
    pub fn path(&self) -> CoverPath {
        self.resolved_path
    }
}

impl<A: Adapter> Drop for CoverSession<'_, A> {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        // Form-patch: fire-and-forget cover_uncover for each module. No reply
        // wait (cannot block in Drop). With a registered anchor this is the
        // recipe's job -- the cleanup_anchor dispatch below runs the stored
        // actions -- so the direct uncover is skipped.
        if self.anchor_pid.is_none()
            && self.resolved_path == CoverPath::FormPatch
            && !self.form_patch_states.is_empty()
        {
            fp_uncover_fire_and_forget(self.rpc, self.adapter, &self.form_patch_states);
        }
        // Unanchored native: fire-and-forget the coverage-mode reset, the
        // peer-side counterpart of `end`'s direct teardown. Without this, an
        // unanchored native session dropped mid-flight would leave the
        // peer's default coverage mode set, instrumenting every module
        // loaded there afterwards.
        if self.anchor_pid.is_none() && self.resolved_path == CoverPath::Native {
            let (_pending_id, msg) = self.rpc.call(
                Atom::known("code"),
                Atom::known("set_coverage_mode"),
                args_set_coverage_mode_none(),
            );
            let _ = self.adapter.send(msg);
            // Nobody polls this correlation: retire the registration so the
            // caller-owned `Rpc` holds no awaiting entry past the drop.
            self.rpc.cancel(_pending_id);
        }
        // Best-effort: send cleanup_anchor without waiting for the reply.
        // We cannot block in Drop; the peer-side anchor handles the rest.
        if let Some((ref pid, action_count)) = self.anchor_pid {
            // Drop is best-effort; an `ActionCountOverflow` here is
            // unreachable in practice (a Rust process holding billions
            // of cleanup actions would have OOM'd long before) and we
            // cannot propagate from Drop. The peer-side anchor still
            // runs cleanup on nodedown via `monitor_node` even if this
            // fire-and-forget dispatch is skipped.
            if let Ok(args) = args_cleanup_anchor_term(pid, action_count) {
                let (_pending_id, msg) = self.rpc.call(
                    Atom::known("erly_companion"),
                    Atom::known("cleanup_anchor"),
                    args,
                );
                let _ = self.adapter.send(msg);
                // Fire-and-forget: retire the registration; the late reply
                // (if any) arrives for an unknown alias and is discarded.
                self.rpc.cancel(_pending_id);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Native path helpers
// ---------------------------------------------------------------------------

fn native_set_coverage_mode<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    mode: CoverageMode,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let (pending_id, msg) = rpc.call(
        Atom::known("code"),
        Atom::known("set_coverage_mode"),
        args_set_coverage_mode(mode),
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "code:set_coverage_mode/1",
    )?;
    parse_set_coverage_mode(reply)
}

/// Reset the peer's node-global coverage mode to `none`.
///
/// Shared with the fleet session's teardown: it is the native path's direct
/// cleanup when no anchor is registered, and the direct rollback when an
/// anchor action update failed before acknowledgement.
pub(crate) fn native_set_coverage_mode_none<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let (pending_id, msg) = rpc.call(
        Atom::known("code"),
        Atom::known("set_coverage_mode"),
        args_set_coverage_mode_none(),
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "code:set_coverage_mode/1 (cleanup)",
    )?;
    parse_set_coverage_mode(reply)
}

// erly-no-badrpc-check: `match` here is on the Result from parse_get_coverage
// (same-crate native.rs), not on a raw RPC reply Term.  parse_get_coverage
// discriminates the {badrpc, _} envelope internally.
fn native_snapshot<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    mode: CoverageMode,
    modules: &[Atom],
    timeout: Duration,
) -> Result<CoverageSnapshot, CoverClientError> {
    let mut snap = CoverageSnapshot {
        modules: Vec::new(),
        mode,
        path_used: CoverPath::Native,
        at: SystemTime::now(),
    };
    pipeline_module_rpcs(
        rpc,
        adapter,
        modules,
        ModuleRpcSpec::code("get_coverage", "code:get_coverage/2"),
        timeout,
        |module| args_get_coverage(mode, module),
        |module, reply| {
            // Best-effort per module: a module that returns NotCovered (was loaded
            // before set_coverage_mode, or is sticky stdlib) is skipped. This is
            // not a hard failure. Only transport or unexpected replies abort.
            match parse_get_coverage(mode, module.clone(), reply, &mut snap) {
                Ok(()) => Ok(()),
                Err(CoverClientError::NotCovered { .. }) => {
                    // Module not instrumented; skip it and continue the survey.
                    Ok(())
                }
                Err(e) => Err(e),
            }
        },
    )?;
    Ok(snap)
}

fn native_reset<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    modules: &[Atom],
    timeout: Duration,
) -> Result<(), CoverClientError> {
    pipeline_module_rpcs(
        rpc,
        adapter,
        modules,
        ModuleRpcSpec::code("reset_coverage", "code:reset_coverage/1"),
        timeout,
        args_reset_coverage,
        |_module, reply| parse_reset_coverage(reply),
    )
}

fn update_anchor_actions<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pid: &Pid,
    actions: Vec<CleanupAction>,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    use crate::anchor::args_update_anchor;
    let (pending_id, msg) = rpc.call(
        Atom::known("erly_companion"),
        Atom::known("update_anchor"),
        args_update_anchor(pid, actions),
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let mut reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:update_anchor/2",
    )?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "erly_companion:update_anchor/2",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        _ => Err(CoverClientError::UnexpectedReply {
            context: "erly_companion:update_anchor/2",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

fn cleanup_anchor_now<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pid: &Pid,
    action_count: usize,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    // The companion's reply window scales with the registered action
    // count; a shorter caller timeout can only expire locally while the
    // peer keeps running actions. Reject before dispatch (mirroring
    // `Anchor::cleanup_now`) so `end` never burns the wire budget on a
    // reply that cannot arrive and then re-dispatches the same cleanup
    // from `Drop`. `end`'s error leaves the `Drop` fallback armed.
    let minimum = crate::anchor::min_cleanup_timeout(action_count);
    if timeout < minimum {
        return Err(anchor_err_to_cover(
            AnchorError::<std::io::Error>::CleanupTimeoutTooShort {
                action_count,
                provided: timeout,
                minimum,
            },
        ));
    }
    dispatch_cleanup_anchor(rpc, adapter, pid, action_count, timeout)
}

/// Dispatch `cleanup_anchor` and decode the reply through the anchor
/// decoder, so the typed cleanup outcomes (`{error, timeout}`,
/// `{error, {action_failures, _}}`) survive instead of collapsing into a
/// shallow shape error.
///
/// No minimum preflight: this is also `begin`'s best-effort rollback
/// dispatch, where a skipped call would leave the peer-side lease alive
/// with no local record and no `Drop` fallback to follow.
fn dispatch_cleanup_anchor<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pid: &Pid,
    action_count: usize,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let args = args_cleanup_anchor_term(pid, action_count)?;
    let (pending_id, msg) = rpc.call(
        Atom::known("erly_companion"),
        Atom::known("cleanup_anchor"),
        args,
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let start = Instant::now();
    let reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:cleanup_anchor/2",
    )?;
    let elapsed = start.elapsed();
    decode_cleanup_now_reply(reply, elapsed)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crate::deps::erly_erldist::{DFlags, DistEvent};
    use dreamvm_test_support::otp_harness::mock::{MockError, MockWaker, extract_alias, mock_rpc};
    use erly_symbols::Ref;

    use super::*;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum PipelineAction {
        Send,
        Poll,
    }

    struct PipelineAdapter {
        actions: Vec<PipelineAction>,
        aliases: VecDeque<(Ref, Pid)>,
        fail_send_at: Option<usize>,
        sends: usize,
    }

    impl PipelineAdapter {
        fn replying() -> Self {
            Self {
                actions: Vec::new(),
                aliases: VecDeque::new(),
                fail_send_at: None,
                sends: 0,
            }
        }

        fn failing_send_at(send_index: usize) -> Self {
            Self {
                fail_send_at: Some(send_index),
                ..Self::replying()
            }
        }
    }

    impl Adapter for PipelineAdapter {
        type Error = MockError;
        type Waker = MockWaker;

        fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
            self.actions.push(PipelineAction::Send);
            let send_index = self.sends;
            self.sends += 1;
            if self.fail_send_at == Some(send_index) {
                return Err(MockError("scripted send failure"));
            }
            let alias = extract_alias(&msg).expect("rpc call carries a reply alias");
            self.aliases.push_back(alias);
            Ok(())
        }

        fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
            self.actions.push(PipelineAction::Poll);
            let mut events = Vec::with_capacity(self.aliases.len());
            while let Some((alias, from)) = self.aliases.pop_front() {
                let tag = Term::List {
                    elements: vec![Term::Atom(Atom::known("alias"))],
                    tail: Box::new(Term::Reference(alias.clone())),
                };
                let message = Term::Tuple(vec![tag, Term::Atom(Atom::known("ok"))]);
                events.push(DistEvent::Message(Box::new(DistMessage::AliasSend {
                    from,
                    alias,
                    message,
                    trace_token: None,
                })));
            }
            Ok(events)
        }

        fn waker(&self) -> Self::Waker {
            MockWaker
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    fn a(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("fits OTP cap")
    }

    fn loaded(names: &[&str]) -> Vec<Atom> {
        names.iter().map(|s| a(s)).collect()
    }

    // Bounded native RPC pipelining

    #[test]
    fn module_rpcs_send_one_bounded_batch_before_polling_replies() {
        let modules = (0..=MAX_IN_FLIGHT_MODULE_RPCS)
            .map(|index| a(&format!("module_{index}")))
            .collect::<Vec<_>>();
        let mut rpc = mock_rpc();
        let mut adapter = PipelineAdapter::replying();

        pipeline_module_rpcs(
            &mut rpc,
            &mut adapter,
            &modules,
            ModuleRpcSpec::code("reset_coverage", "code:reset_coverage/1"),
            Duration::from_millis(20),
            |_| Term::Nil,
            |_module, _reply| Ok(()),
        )
        .expect("all pipelined replies succeed");

        let first_poll = adapter
            .actions
            .iter()
            .position(|action| *action == PipelineAction::Poll)
            .expect("the batch is polled");
        assert_eq!(first_poll, MAX_IN_FLIGHT_MODULE_RPCS);
        let largest_send_run = adapter
            .actions
            .split(|action| *action == PipelineAction::Poll)
            .map(<[PipelineAction]>::len)
            .max()
            .unwrap_or(0);
        assert_eq!(largest_send_run, MAX_IN_FLIGHT_MODULE_RPCS);
        assert_eq!(
            adapter
                .actions
                .iter()
                .filter(|action| **action == PipelineAction::Send)
                .count(),
            modules.len()
        );
        assert_eq!(
            adapter
                .actions
                .iter()
                .filter(|action| **action == PipelineAction::Poll)
                .count(),
            2
        );
        assert_eq!(rpc._test_pending_count(), 0);
    }

    #[test]
    fn module_rpc_send_failure_cancels_every_pending_call() {
        let modules = loaded(&["first", "second", "third", "fourth"]);
        let mut rpc = mock_rpc();
        let mut adapter = PipelineAdapter::failing_send_at(2);

        let error = pipeline_module_rpcs(
            &mut rpc,
            &mut adapter,
            &modules,
            ModuleRpcSpec::code("reset_coverage", "code:reset_coverage/1"),
            Duration::from_millis(20),
            |_| Term::Nil,
            |_module, _reply| Ok(()),
        )
        .expect_err("the third send fails");

        assert!(matches!(error, CoverClientError::Adapter { .. }));
        assert_eq!(
            adapter.actions,
            vec![
                PipelineAction::Send,
                PipelineAction::Send,
                PipelineAction::Send,
            ]
        );
        assert_eq!(rpc._test_pending_count(), 0);
    }

    #[test]
    fn module_rpc_reply_failure_cancels_every_remaining_pending_call() {
        let modules = loaded(&["first", "second", "third", "fourth"]);
        let mut rpc = mock_rpc();
        let mut adapter = PipelineAdapter::replying();

        let error = pipeline_module_rpcs(
            &mut rpc,
            &mut adapter,
            &modules,
            ModuleRpcSpec::code("get_coverage", "code:get_coverage/2"),
            Duration::from_millis(20),
            |_| Term::Nil,
            |_module, _reply| {
                Err(CoverClientError::UnexpectedReply {
                    context: "code:get_coverage/2",
                    term: erly_etf::TermDescription::OtherShape,
                })
            },
        )
        .expect_err("the first reply is rejected");

        assert!(matches!(error, CoverClientError::UnexpectedReply { .. }));
        assert_eq!(
            adapter.actions,
            vec![
                PipelineAction::Send,
                PipelineAction::Send,
                PipelineAction::Send,
                PipelineAction::Send,
                PipelineAction::Poll,
            ]
        );
        assert_eq!(rpc._test_pending_count(), 0);
    }

    // ---- ModuleFilter::Exclude resolution ----

    #[test]
    fn exclude_filter_drops_named_modules() {
        let all = loaded(&["app_a", "app_b", "legacy_mod", "other"]);
        let filter = ModuleFilter::Exclude(vec![a("legacy_mod")]);
        let result = resolve_module_filter(&filter, &all);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert!(
            !names.contains(&"legacy_mod"),
            "excluded module still present"
        );
        assert!(names.contains(&"app_a"));
        assert!(names.contains(&"app_b"));
        assert!(names.contains(&"other"));
    }

    #[test]
    fn exclude_filter_empty_exclusion_list_passes_all() {
        // An empty Exclude list is valid; it keeps everything (modulo stdlib filter).
        // resolve_module_filter does NOT apply is_stdlib_module for Exclude --
        // that only applies to All. So an empty exclusion keeps everything.
        let all = loaded(&["app_a", "app_b"]);
        let filter = ModuleFilter::Exclude(vec![]);
        let result = resolve_module_filter(&filter, &all);
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn exclude_filter_drops_multiple_modules() {
        let all = loaded(&["a", "b", "c", "d"]);
        let filter = ModuleFilter::Exclude(vec![a("b"), a("d")]);
        let result = resolve_module_filter(&filter, &all);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert_eq!(result.len(), 2);
        assert!(names.contains(&"a"));
        assert!(names.contains(&"c"));
    }

    // ---- ModuleFilter::Include resolution ----

    #[test]
    fn include_filter_returns_exactly_the_named_set() {
        let all = loaded(&["app_a", "app_b", "kernel", "stdlib"]);
        let filter = ModuleFilter::Include(vec![a("app_a"), a("app_b")]);
        let result = resolve_module_filter(&filter, &all);
        // Include is passthrough: returns the named list regardless of loaded set.
        assert_eq!(result.len(), 2);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert!(names.contains(&"app_a"));
        assert!(names.contains(&"app_b"));
    }

    #[test]
    fn include_filter_does_not_apply_stdlib_skip() {
        // Include bypasses is_stdlib_module: if the caller names kernel, they get kernel.
        let all = loaded(&["kernel", "app_a"]);
        let filter = ModuleFilter::Include(vec![a("kernel")]);
        let result = resolve_module_filter(&filter, &all);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].as_str(), "kernel");
    }

    // ---- ModuleFilter::All resolution (stdlib excluded) ----

    #[test]
    fn all_filter_excludes_stdlib_modules() {
        // kernel is a stdlib module; app_a is not.
        let all = loaded(&["kernel", "app_a"]);
        let filter = ModuleFilter::All;
        let result = resolve_module_filter(&filter, &all);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert!(
            !names.contains(&"kernel"),
            "kernel should be excluded by All"
        );
        assert!(names.contains(&"app_a"));
    }
}
