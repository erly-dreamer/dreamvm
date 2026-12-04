//! [`Anchor`] handle: peer-side cleanup-on-disconnect primitive.
//!
//! Owns the peer-side anchor pid and borrows the `Rpc` state machine and
//! [`Adapter`] for the lifetime of the install. The peer-side process is
//! the authoritative cleanup mechanism; this handle is the user-facing
//! API for `update` / `ping` / `cleanup_now`.

use std::time::{Duration, Instant};

use crate::deps::erly_companion_beams::COMPANION_PROTOCOL_VSN;
use crate::deps::erly_erldist::{DistEvent, DistMessage};
use crate::deps::erly_rpc::{PendingId, Rpc, Status};
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use crate::deps::erly_erldist::Adapter;

use crate::anchor::decoding::{
    decode_cleanup_anchor, decode_dismiss_anchor, decode_install_anchor, decode_load_binary,
    decode_otp_release, decode_ping_anchor, decode_update_anchor, decode_version,
};
use crate::anchor::encoding::{
    args_cleanup_anchor, args_dismiss_anchor, args_install_anchor, args_load_binary,
    args_ping_anchor, args_system_info_otp_release, args_update_anchor, args_version,
};
use crate::anchor::error::{AnchorError, CompanionError, OrphanState};
use crate::anchor::types::CleanupAction;

/// Compile-time minimum acceptable companion protocol version.
///
/// Equals [`erly_beam::companion::COMPANION_PROTOCOL_VSN`]; the bundled
/// blobs must speak this version or higher.
pub const MIN_COMPANION_VERSION: u32 = COMPANION_PROTOCOL_VSN;

/// Minimum sensible cleanup timeout for an anchor with `action_count`
/// registered actions.
///
/// The companion enforces a per-action 5 s cap plus a 1 s dispatch margin
/// (the `ACTION_TIMEOUT_MS` and `DISPATCH_MARGIN_MS` constants behind
/// `reply_timeout_for/1` on the peer side). A caller-side timeout shorter
/// than this guarantees the caller times out before the companion can
/// report [`CompanionError::CleanupTimeoutStillRunning`], collapsing
/// useful recovery signal into a generic caller-side timeout.
///
/// [`Anchor::cleanup_now`] rejects timeouts shorter than this with
/// [`AnchorError::CleanupTimeoutTooShort`].
pub fn min_cleanup_timeout(action_count: usize) -> Duration {
    // Constants must match the companion's `ACTION_TIMEOUT_MS` and
    // `DISPATCH_MARGIN_MS`. Bumping either side without the other
    // breaks the size-correctly contract; the values are duplicated
    // here deliberately so the helper has no Erlang-side dependency.
    let count = u32::try_from(action_count).unwrap_or(u32::MAX);
    Duration::from_secs(5)
        .saturating_mul(count)
        .saturating_add(Duration::from_secs(1))
}

// ---------------------------------------------------------------------------
// Anchor
// ---------------------------------------------------------------------------

/// A live anchor handle for a peer-side cleanup-on-disconnect process.
///
/// Constructed by [`Anchor::install`], which:
/// 1. Queries the peer's OTP major version.
/// 2. Picks the matching `.beam` from `erly-beam`.
/// 3. Loads it onto the peer via `code:load_binary/3`.
/// 4. Probes the companion version; aborts on mismatch.
/// 5. Calls `erly_companion:install_anchor/2` and holds the returned pid.
///
/// `Drop` is fire-and-forget: it does not issue an RPC. The peer-side
/// anchor process owns the cleanup-on-disconnect contract.
pub struct Anchor<'a, A: Adapter> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
    anchor_pid: Pid,
    // Number of cleanup actions currently registered on the peer-side anchor.
    // Starts at the install-time action count; updated by `update`. Used to
    // compute the scaled reply timeout in `cleanup_now` so that a large
    // action list does not false-timeout while the peer is still running.
    action_count: usize,
    // Retained so callers can inspect or for future discover-and-adopt.
    #[allow(dead_code)]
    local_node: NodeName,
}

impl<'a, A: Adapter> Anchor<'a, A> {
    /// Install an anchor on the peer.
    ///
    /// Steps (in order):
    /// 1. Query `erlang:system_info(otp_release)` to determine the peer's
    ///    OTP major (used to pick the bundled `.beam` if a load is
    ///    needed).
    /// 2. Pick the matching `.beam` from `erly-beam`; surface
    ///    [`CompanionError::PeerOtpUnsupported`] if none matches.
    /// 3. Probe `erly_companion:version/0` BEFORE loading. Branch:
    ///    - integer matching [`MIN_COMPANION_VERSION`] or higher: the
    ///      companion is already loaded at the right version; skip the
    ///      load and proceed.
    ///    - integer below [`MIN_COMPANION_VERSION`]: surface
    ///      [`CompanionError::CompanionVsnMismatch`] WITHOUT loading
    ///      (a probe-first ordering keeps a wrong-version peer's
    ///      existing companion untouched).
    ///    - `{badrpc, {'EXIT', {undef, _}}}` (companion not loaded):
    ///      load the bundled `.beam` via `code:load_binary/3` and
    ///      re-probe `version/0`. If the re-probe returns a wrong
    ///      integer, [`CompanionError::CompanionVsnMismatch`] surfaces
    ///      (now the binary IS loaded); if the re-probe still returns
    ///      the `undef` shape, [`CompanionError::CompanionNotLoaded`]
    ///      surfaces.
    /// 4. Call `erly_companion:install_anchor/2`; return handle.
    ///
    /// If step 4's reply is lost mid-flight -- the connection closes, the
    /// deadline expires, or the adapter fails locally -- returns
    /// [`AnchorError::OrphanedInstall`]. `DisconnectFired` is reserved for
    /// an observed connection close; a local adapter failure surfaces
    /// `Unknown` instead, because it establishes neither delivery nor the
    /// peer's observation of a disconnect. Neither variant claims that the
    /// peer accepted the install and spawned the anchor process.
    // erly-no-badrpc-check: the `match initial_probe` arm here matches on
    // ProbeOutcome (a local enum), not on a raw RPC reply Term.  Every
    // drive_pending result is immediately passed to a sibling-module decode
    // helper (`crate::anchor::decoding::{decode_otp_release,
    // decode_load_binary}`) or to probe_companion_version, each of which
    // carries its own badrpc guard in that decoding module.
    pub fn install(
        rpc: &'a mut Rpc,
        adapter: &'a mut A,
        local_node: NodeName,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<Self, AnchorError<A::Error>> {
        let action_count = actions.len();
        // Step 1: query OTP major version. Done first so we can pick the
        // matching bundled .beam if step 3 determines we need to load one.
        let (pending_id, msg) = rpc.call(
            atom("erlang"),
            atom("system_info"),
            args_system_info_otp_release(),
        );
        send_msg(rpc, adapter, pending_id, msg)?;
        let release_reply = drive_pending(
            adapter,
            rpc,
            pending_id,
            timeout,
            "erlang:system_info(otp_release)",
        )?;

        let beams = crate::deps::erly_companion_beams::all();
        let supported_range = otp_range(beams);
        let otp_major = decode_otp_release(release_reply)?;

        // Step 2: pick matching .beam (eagerly, so a missing OTP version
        // surfaces before we waste an RPC on the version probe).
        let companion_beam = crate::deps::erly_companion_beams::for_otp_major(otp_major)
            .ok_or_else(|| {
                AnchorError::Companion(CompanionError::PeerOtpUnsupported {
                    saw: otp_major,
                    range: supported_range,
                })
            })?;

        // Step 3: probe companion version BEFORE loading the .beam. A
        // wrong-version peer's existing companion stays untouched.
        let initial_probe = probe_companion_version(adapter, rpc, timeout)?;
        match initial_probe {
            ProbeOutcome::Loaded { peer_vsn } if peer_vsn >= MIN_COMPANION_VERSION => {
                // Already loaded at acceptable version: skip the load.
            }
            ProbeOutcome::Loaded { peer_vsn } => {
                // Loaded but wrong version: surface mismatch WITHOUT loading.
                return Err(AnchorError::Companion(
                    CompanionError::CompanionVsnMismatch {
                        peer_vsn,
                        our_vsn: MIN_COMPANION_VERSION,
                    },
                ));
            }
            ProbeOutcome::NotLoaded => {
                // Companion absent: load the bundled .beam, then re-probe.
                let (pending_id, msg) = rpc.call(
                    atom("code"),
                    atom("load_binary"),
                    args_load_binary(companion_beam.bytes),
                );
                send_msg(rpc, adapter, pending_id, msg)?;
                let load_reply =
                    drive_pending(adapter, rpc, pending_id, timeout, "code:load_binary")?;
                decode_load_binary(load_reply)?;

                // Re-probe; if still wrong the binary IS loaded but we
                // surface a mismatch (a stale or otherwise wrong version
                // is now on the peer's code path, deliberately so we
                // observe the actual mismatch shape).
                let post_load = probe_companion_version(adapter, rpc, timeout)?;
                match post_load {
                    ProbeOutcome::Loaded { peer_vsn } if peer_vsn >= MIN_COMPANION_VERSION => {
                        // Loaded at acceptable version: proceed.
                    }
                    ProbeOutcome::Loaded { peer_vsn } => {
                        return Err(AnchorError::Companion(
                            CompanionError::CompanionVsnMismatch {
                                peer_vsn,
                                our_vsn: MIN_COMPANION_VERSION,
                            },
                        ));
                    }
                    ProbeOutcome::NotLoaded => {
                        // Post-load re-probe still reports `undef`: the load
                        // succeeded (load_binary returned `{module, _}`) but
                        // the version probe cannot reach the module. Either
                        // the load was silently rejected or a concurrent
                        // code-purge raced it. Surface the typed
                        // `CompanionNotLoaded` variant rather than fabricating
                        // a `peer_vsn` we never saw.
                        return Err(AnchorError::Companion(CompanionError::CompanionNotLoaded {
                            our_vsn: MIN_COMPANION_VERSION,
                        }));
                    }
                }
            }
        }

        // Step 5: install the anchor. This is the mid-install failure zone:
        // if the RPC has been sent but the reply does not arrive, the peer
        // has already spawned the anchor process.
        let (pending_id, msg) = rpc.call(
            atom("erly_companion"),
            atom("install_anchor"),
            args_install_anchor(&local_node, actions),
        );
        send_msg(rpc, adapter, pending_id, msg)?;

        // Drive the pending with orphan-aware error handling.
        let anchor_pid = drive_install_pending(adapter, rpc, pending_id, timeout)?;

        Ok(Self {
            rpc,
            adapter,
            anchor_pid,
            action_count,
            local_node,
        })
    }

    /// Replace the cleanup action list on the live anchor.
    ///
    /// On success the tracked action count is the acknowledged list size.
    /// On a failure after the request was sent (timeout, transport, or
    /// decode error) the peer may hold either the old or the new list, so
    /// the tracked count is raised to the larger of the two: a later
    /// [`cleanup_now`](Self::cleanup_now) then budgets for whichever list
    /// the peer actually holds. A peer-side rejection (e.g.
    /// [`CompanionError::InvalidAction`]) leaves the old list in place;
    /// the raised count only makes the cleanup floor longer, never
    /// shorter.
    pub fn update(
        &mut self,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorError<A::Error>> {
        let new_count = actions.len();
        let (pending_id, msg) = self.rpc.call(
            atom("erly_companion"),
            atom("update_anchor"),
            args_update_anchor(&self.anchor_pid, actions),
        );
        send_msg(self.rpc, self.adapter, pending_id, msg)?;
        let result = drive_pending(
            self.adapter,
            self.rpc,
            pending_id,
            timeout,
            "erly_companion:update_anchor",
        )
        .and_then(decode_update_anchor);
        if let Err(e) = result {
            self.action_count = self.action_count.max(new_count);
            return Err(e);
        }
        // The peer acknowledged the new list.
        self.action_count = new_count;
        Ok(())
    }

    /// Verify the peer-side anchor process is alive.
    pub fn ping(&mut self, timeout: Duration) -> Result<(), AnchorError<A::Error>> {
        let (pending_id, msg) = self.rpc.call(
            atom("erly_companion"),
            atom("ping_anchor"),
            args_ping_anchor(&self.anchor_pid),
        );
        send_msg(self.rpc, self.adapter, pending_id, msg)?;
        let reply = drive_pending(
            self.adapter,
            self.rpc,
            pending_id,
            timeout,
            "erly_companion:ping_anchor",
        )?;
        decode_ping_anchor(reply)
    }

    /// Run cleanup actions immediately and terminate the anchor process.
    ///
    /// Consumes `self`; the synchronous reply confirms the actions
    /// completed (or surfaces the typed error).
    ///
    /// Local preflight failures ([`AnchorError::CleanupTimeoutTooShort`] and
    /// [`AnchorError::ActionCountOverflow`]) are raised before any RPC is
    /// created, but they still consume the handle: nothing was sent to the
    /// peer, and the peer-side anchor stays alive until the connection
    /// drops, at which point it runs its actions on `{nodedown, _}`. Size
    /// `timeout` with [`min_cleanup_timeout`]`(action_count)` before
    /// calling.
    ///
    /// On success (`Ok(())`) all actions ran. On
    /// [`CompanionError::CleanupFailed`] the peer ran all actions but one or
    /// more raised exceptions: the caller should escalate. On
    /// [`CompanionError::CleanupTimeoutStillRunning`] the reply window expired
    /// before the anchor responded. That result cannot be retried: the
    /// cleanup is one-shot and the anchor exits once it finishes, so a
    /// second RPC would surface `noproc`. Save
    /// [`Anchor::anchor_pid`](Self::anchor_pid) before calling and
    /// observe liveness later with `ping_anchor/1` over a usable
    /// connection.
    pub fn cleanup_now(self, timeout: Duration) -> Result<(), AnchorError<A::Error>> {
        let action_count = self.action_count;
        let args = args_cleanup_anchor(&self.anchor_pid, action_count)?;
        let minimum = min_cleanup_timeout(action_count);
        if timeout < minimum {
            return Err(AnchorError::CleanupTimeoutTooShort {
                action_count,
                provided: timeout,
                minimum,
            });
        }
        let (pending_id, msg) = self
            .rpc
            .call(atom("erly_companion"), atom("cleanup_anchor"), args);
        send_msg(self.rpc, self.adapter, pending_id, msg)?;
        let start = Instant::now();
        let reply = drive_pending(
            self.adapter,
            self.rpc,
            pending_id,
            timeout,
            "erly_companion:cleanup_anchor",
        )?;
        let elapsed = start.elapsed();
        decode_cleanup_anchor(reply, elapsed)
    }

    /// Terminate the peer-side anchor WITHOUT running its actions.
    ///
    /// Consumes `self`; the synchronous reply confirms the anchor has
    /// exited without executing the registered cleanup actions.
    ///
    /// This is the graceful-completion counterpart to
    /// [`cleanup_now`](Self::cleanup_now) (which runs them). Use `dismiss`
    /// after a destructive operation succeeds and the revert anchor should
    /// NOT fire -- for example, after `supervisor:start_child` succeeds, call
    /// `dismiss` to keep the child rather than letting the revert run on
    /// caller-death. For symmetric verbs where the revert equals the
    /// completion (e.g. `sys:suspend` -> `resume`), `cleanup_now` already
    /// suffices: both the success path and the caller-death path run
    /// `resume`.
    pub fn dismiss(self, timeout: Duration) -> Result<(), AnchorError<A::Error>> {
        let (pending_id, msg) = self.rpc.call(
            atom("erly_companion"),
            atom("dismiss_anchor"),
            args_dismiss_anchor(&self.anchor_pid),
        );
        send_msg(self.rpc, self.adapter, pending_id, msg)?;
        let reply = drive_pending(
            self.adapter,
            self.rpc,
            pending_id,
            timeout,
            "erly_companion:dismiss_anchor",
        )?;
        decode_dismiss_anchor(reply)
    }

    /// The peer-side anchor pid. Introspection only.
    pub fn anchor_pid(&self) -> &Pid {
        &self.anchor_pid
    }
}

impl<A: Adapter> Drop for Anchor<'_, A> {
    /// Best-effort fire-and-forget. Does not issue an RPC: the peer-side
    /// anchor process owns the cleanup-on-disconnect contract. The Rust
    /// handle going out of scope does not by itself drop the dist channel;
    /// the caller's connection lifecycle owns that.
    ///
    /// Callers who care about cleanup errors call `cleanup_now()`.
    fn drop(&mut self) {
        // Nothing to do: the peer-side process monitors the dist channel
        // and runs actions on {nodedown, _}. Drop is documented as
        // fire-and-forget per scope doc Behavioural guarantee #3.
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom fits OTP cap")
}

fn send_msg<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pending_id: PendingId,
    msg: DistMessage,
) -> Result<(), AnchorError<A::Error>> {
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry and its alias-index
        // entry; a rejected send would otherwise leave them awaiting in the
        // caller-owned `Rpc` after this method returns. Cancel -- matching
        // the timeout path and the generic blocking client's initial-send
        // disposition -- so the correlation is retired before the error
        // surfaces.
        rpc.cancel(pending_id);
        return Err(AnchorError::Adapter(e));
    }
    Ok(())
}

/// Drive a pending RPC to completion within `timeout`.
///
/// `call` is the companion function label used in the `Timeout` variant
/// so callers can see which RPC timed out.
///
/// Returns:
/// - `Ok(Term)` on `Status::Ready`.
/// - `Err(AnchorError::Rpc(Status::Unknown))` when the dist channel
///   closes before the reply arrives.
/// - `Err(AnchorError::Timeout { call })` when the caller-side deadline
///   expires. `Rpc::cancel` runs before the error is returned, so the
///   pending entry and its alias-index entry are gone; a follow-up
///   `poll` returns `Status::Unknown`, not `Status::Pending`.
fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
    call: &'static str,
) -> Result<Term, AnchorError<A::Error>> {
    crate::deps::erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        crate::deps::erly_rpc_blocking::DriveError::Timeout => AnchorError::Timeout { call },
        crate::deps::erly_rpc_blocking::DriveError::NodeDown => AnchorError::Rpc(Status::Unknown),
        crate::deps::erly_rpc_blocking::DriveError::Adapter(e) => AnchorError::Adapter(e),
    })
}

/// Drive the `install_anchor` pending with orphan-aware error semantics.
///
/// If the reply arrives, decode it normally. If the connection closes
/// (`Status::Unknown`) before the reply arrives, return
/// `OrphanedInstall { last_known_state: DisconnectFired }`. If the
/// receive times out, return
/// `OrphanedInstall { last_known_state: Unknown }`.
///
/// A local adapter failure (poll or outbound-send error) returns
/// `OrphanedInstall { last_known_state: Unknown }` rather than
/// `DisconnectFired`: the transport broke on our side, which establishes
/// neither that the peer delivered the install request nor that the peer
/// observed a disconnect. Every terminal adapter-error return cancels the
/// pending correlation first, so the caller-owned `Rpc` holds no awaiting
/// entry after the method returns.
///
/// The disconnect and timeout paths are separate match arms rather than a
/// single `|`-joined arm with a guard, so a real adapter error is not
/// swallowed alongside the timeout path.
///
/// Both deadline checks route through [`finalize_install_on_deadline`], which
/// mirrors `erly_dist::blocking::rpc::drive::finalize_on_deadline`: one non-blocking
/// `poll(ZERO)` drains a reply the peer already sent but that is still sitting
/// in the adapter's inbound buffer when the deadline fires (the race window is
/// the `take_outbound` / `adapter.send` drain, which runs after the loop's last
/// `adapter.poll`). Without it, a coincident-deadline reply would be lost to a
/// false `OrphanedInstall { Unknown }`.
fn drive_install_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
) -> Result<Pid, AnchorError<A::Error>> {
    // Saturate instead of panicking: `Instant + Duration` panics when the
    // sum is unrepresentable, and the caller-supplied timeout has no upper
    // bound (same shape as `erly_dist::blocking::internal::deadline_after`).
    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(60 * 60 * 24 * 365 * 10));
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            // A reply may have landed in the adapter's inbound buffer during
            // the previous iteration's send drain; drain it once more before
            // declaring the timeout (mirrors gen.erl do_call, which selects
            // the reply arm in the same receive that observes the timeout).
            return finalize_install_on_deadline(adapter, rpc, pending_id);
        }
        let events = match adapter.poll(remaining.min(Duration::from_millis(200))) {
            Ok(evs) => evs,
            Err(_e) => {
                rpc.cancel(pending_id);
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::Unknown,
                });
            }
        };
        // `on_event` takes the event by value so a reply term moves into the
        // pending entry instead of being copied out of a borrow; the
        // closed-in-this-batch flag the timeout arm below reads is therefore
        // computed here, while the events are still in hand.
        let mut closed = false;
        for ev in events {
            closed |= matches!(ev, DistEvent::Closed { .. });
            rpc.on_event(ev);
        }
        // Drain auto-replies (e.g. MONITOR_P_EXIT { noproc } for peer
        // monitors against our synthesised self_pid; see Rpc::on_event).
        // A send failure here is a local transport break: cancel the
        // correlation and surface the unknown-orphan state.
        while let Some(out) = rpc.take_outbound() {
            if adapter.send(out).is_err() {
                rpc.cancel(pending_id);
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::Unknown,
                });
            }
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => {
                // Happy path: reply arrived -- decode it.
                return decode_install_anchor(reply);
            }
            Status::Unknown => {
                // Connection dropped before reply arrived.
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::DisconnectFired,
                });
            }
            Status::Pending => {
                if closed {
                    // Closed event landed but Rpc::poll still shows Pending
                    // (the on_event callback may have cleared pending entries
                    // already, but poll returned Pending meaning the entry is
                    // gone). Treat as disconnect.
                    return Err(AnchorError::OrphanedInstall {
                        last_known_state: OrphanState::DisconnectFired,
                    });
                }
                if Instant::now() >= deadline {
                    // Same race as the top-of-loop branch: the peer's reply
                    // may have arrived in the OS receive buffer while the
                    // auto-reply drain was running. Drain it before declaring
                    // the timeout.
                    return finalize_install_on_deadline(adapter, rpc, pending_id);
                }
            }
        }
    }
}

/// Final non-blocking drain of the adapter before declaring the install
/// timed out.
///
/// A reply the peer already sent may be sitting unread in the adapter's
/// inbound buffer when the deadline fires: between the previous `poll` and
/// the deadline check, the reply can land while the loop is inside
/// `take_outbound` / `adapter.send`. OTP's `gen:call` (`gen.erl` `do_call/4`)
/// avoids losing such a reply by selecting the reply arm in the same
/// `receive` that observes the timeout and doing one final zero-time
/// receive after demonitoring, so a reply already visible in the caller's
/// mailbox is never lost to a coincident deadline. (A reply the remote is
/// still computing is a different case: the deadline genuinely fires.)
///
/// One non-blocking `poll(ZERO)` drains whatever is buffered, feeds it to
/// the `Rpc`, re-drains outbound, and re-checks the pending slot. `Ready`
/// and the disconnect paths take precedence over the timeout for the same
/// reason as the in-loop match: a reply we already received is observable
/// data, not the race the deadline check is for. Mirrors
/// `erly_dist::blocking::rpc::drive::finalize_on_deadline`.
fn finalize_install_on_deadline<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
) -> Result<Pid, AnchorError<A::Error>> {
    let events = match adapter.poll(Duration::ZERO) {
        Ok(evs) => evs,
        Err(_e) => {
            // Adapter error during the final drain: the transport broke on
            // our side, which establishes neither delivery nor the peer's
            // observation of a disconnect. Cancel and surface Unknown.
            rpc.cancel(pending_id);
            return Err(AnchorError::OrphanedInstall {
                last_known_state: OrphanState::Unknown,
            });
        }
    };
    // Same ownership handling as the in-loop drain above: read the
    // closed-in-this-batch flag off each event before it moves.
    let mut closed = false;
    for ev in events {
        closed |= matches!(ev, DistEvent::Closed { .. });
        rpc.on_event(ev);
    }
    // Drain auto-replies generated by the final event batch. A send failure
    // here is the same local transport break as the in-loop drain.
    while let Some(out) = rpc.take_outbound() {
        if adapter.send(out).is_err() {
            rpc.cancel(pending_id);
            return Err(AnchorError::OrphanedInstall {
                last_known_state: OrphanState::Unknown,
            });
        }
    }
    match rpc.poll(pending_id) {
        Status::Ready(reply) => decode_install_anchor(reply),
        Status::Unknown => Err(AnchorError::OrphanedInstall {
            last_known_state: OrphanState::DisconnectFired,
        }),
        Status::Pending => {
            if closed {
                // Closed event landed but Rpc::poll still shows Pending.
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::DisconnectFired,
                });
            }
            // Genuine timeout: cancel the pending entry before returning so it
            // does not sit in the Rpc state machine indefinitely (the caller
            // can no longer cancel after the PendingId drops out of scope).
            rpc.cancel(pending_id);
            Err(AnchorError::OrphanedInstall {
                last_known_state: OrphanState::Unknown,
            })
        }
    }
}

/// Outcome of probing `erly_companion:version/0` over RPC.
///
/// Used by [`Anchor::install`] to branch on the probe-first ordering:
/// a wrong-version peer's existing companion stays untouched, while a
/// not-loaded companion triggers the bundled `.beam` load.
enum ProbeOutcome {
    /// Companion responded with a version integer.
    Loaded { peer_vsn: u32 },
    /// Companion responded with `{badrpc, {'EXIT', {undef, _}}}`,
    /// meaning the module is not loaded on the peer.
    NotLoaded,
}

/// Probe `erly_companion:version/0` and classify the reply into a
/// [`ProbeOutcome`].
///
/// Catches the specific `{badrpc, {'EXIT', {undef, _}}}` shape that
/// indicates the companion is not loaded (`code_server` translates a
/// call to an undefined module into an `undef` exception, which OTP's
/// `rpc:call/4` wraps in `{badrpc, {'EXIT', {undef, _}}}` per
/// `rpc.erl::rpcify_exception/1`). Any other `BadRpc` shape
/// (nodedown, system_limit, ...) propagates unchanged.
// erly-no-badrpc-check: the `match` here is on the Result of decode_version
// (erly_inspect::anchor::decoding), which carries check_badrpc at its top and
// surfaces AnchorError::BadRpc on any {badrpc, _} shape.  The match arm for
// AnchorError::BadRpc then calls is_badrpc_undef to split the undef case from
// all others; non-undef BadRpc propagates as Err(AnchorError::BadRpc{..}).
fn probe_companion_version<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    timeout: Duration,
) -> Result<ProbeOutcome, AnchorError<A::Error>> {
    let (pending_id, msg) = rpc.call(atom("erly_companion"), atom("version"), args_version());
    send_msg(rpc, adapter, pending_id, msg)?;
    let reply = drive_pending(adapter, rpc, pending_id, timeout, "erly_companion:version")?;
    match decode_version::<A::Error>(reply) {
        Ok(peer_vsn) => Ok(ProbeOutcome::Loaded { peer_vsn }),
        Err(AnchorError::BadRpc { call, reason }) => {
            if is_badrpc_undef(&reason) {
                Ok(ProbeOutcome::NotLoaded)
            } else {
                Err(AnchorError::BadRpc { call, reason })
            }
        }
        Err(other) => Err(other),
    }
}

/// `true` when `reason` matches `{'EXIT', {undef, _}}`, the inner
/// shape that OTP's `rpc:call/4` produces for a call to an undefined
/// module (`code_server` raises `undef`, `rpcify_exception/1` wraps it
/// with the `EXIT` envelope).
fn is_badrpc_undef(reason: &Term) -> bool {
    let Term::Tuple(outer) = reason else {
        return false;
    };
    if outer.len() != 2 {
        return false;
    }
    let Term::Atom(tag) = &outer[0] else {
        return false;
    };
    if tag.as_str() != "EXIT" {
        return false;
    }
    let Term::Tuple(inner) = &outer[1] else {
        return false;
    };
    if inner.len() != 2 {
        return false;
    }
    matches!(&inner[0], Term::Atom(a) if a.as_str() == "undef")
}

/// Compute the (min, max) OTP major range from the bundled beams slice.
fn otp_range(beams: &[crate::deps::erly_companion_beams::CompanionBeam]) -> (u32, u32) {
    let min = beams.iter().map(|b| b.otp_major).min().unwrap_or(0);
    let max = beams.iter().map(|b| b.otp_major).max().unwrap_or(0);
    (min, max)
}

#[cfg(test)]
mod tests {
    use super::min_cleanup_timeout;

    use std::time::Duration;

    #[test]
    fn min_cleanup_timeout_does_not_truncate_large_action_count() {
        assert_eq!(min_cleanup_timeout(0), Duration::from_secs(1));
        assert_eq!(min_cleanup_timeout(2), Duration::from_secs(11));

        let capped = Duration::from_secs(5)
            .saturating_mul(u32::MAX)
            .saturating_add(Duration::from_secs(1));

        assert_eq!(min_cleanup_timeout(u32::MAX as usize), capped);
        // `u32::MAX + 1` is not representable in a 32-bit usize; only a
        // 64-bit target can express a count above the u32 scale.
        #[cfg(target_pointer_width = "64")]
        assert_eq!(min_cleanup_timeout((u32::MAX as usize) + 1), capped);
        assert_eq!(min_cleanup_timeout(usize::MAX), capped);
    }
}
